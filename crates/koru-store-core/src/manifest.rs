// SPDX-License-Identifier: MPL-2.0

//! The one Loro shape the store defines.
//!
//! Everything else a workspace holds is opaque to the store — checkpoint bytes
//! and update bytes, whose meaning belongs to the application. The manifest is
//! the exception, and it exists for exactly one reason: **a workspace has to be
//! listable without opening every document in it.** That is what makes lazy
//! loading possible, and lazy loading is what keeps store startup independent
//! of how much a person has written.
//!
//! ```text
//! meta      : LoroMap    workspace_id, name, created_at, schema_version
//! documents : LoroTree   one node per document
//!                        meta = { doc_id, title, kind, deletions? }
//! ```
//!
//! A deletion adds a uniquely identified record to the mergeable `deletions`
//! map. Restore removes only the records visible to it, so a concurrent unseen
//! deletion remains active. The legacy `trashed_at`/`trashed_by` fields are
//! maintained as display hints but are not lifecycle truth in a v2 manifest.
//!
//! ## Why a tree, and why a map value for the title
//!
//! **`LoroTree` for the document list**, not a list: it already gives ordered,
//! movable, nestable children through `mov_to(tid, parent, index)`. A second
//! ordering mechanism beside it would be a second thing to converge.
//!
//! **The title is a map value, not a `LoroText`.** A `LoroText` would merge two
//! concurrent renames character by character, and "Quarterly Plaarterly Plann"
//! is a worse answer than either edit winning outright. A map key is a
//! last-writer-wins register, which is the semantic a title actually wants.
//! Body text, where merging *is* right, lives in the document — which is not
//! this file's business.
//!
//! ## Two Loro facts this file is built around
//!
//! - **`get_or_create_container` is deprecated and diverges.** It creates
//!   op-id children, so two peers creating the same node concurrently end up
//!   with two containers and one wins. `ensure_mergeable_map` is used wherever
//!   peers can race.
//! - **There is no mergeable `LoroTree::create`.** Two peers can each create a
//!   document entry before they meet, and nothing prevents it — which is fine,
//!   because two documents *are* two documents. What it does mean is that
//!   nothing here may assume a `DocumentId` maps to exactly one `TreeID`
//!   without checking; [`Manifest::reindex`] resolves duplicates by keeping the
//!   lowest `TreeID`, deterministically on every replica.

use std::collections::HashMap;

use loro::{ExportMode, LoroDoc, LoroMap, LoroValue, TreeID, TreeParentId, ValueOrContainer};

use crate::errors::{Code, Error, Result};
use crate::ids::{DocumentId, WorkspaceId};
use crate::model::{DocumentEntry, Timestamp};
use crate::version::{CRDT_SCHEMA_VERSION, Compatibility};

const C_META: &str = "meta";

fn shared_operations(doc: &LoroDoc, from: &loro::VersionVector) -> bool {
    doc.export_json_updates_without_peer_compression(from, &doc.oplog_vv()).changes.iter().any(|change| change.ops.iter().any(|op| {
        if !matches!(&op.container, loro::ContainerID::Root { name, .. } if name.as_str() == "meta") { return false; }
        match &op.content {
            loro::JsonOpContent::Map(loro::JsonMapOp::Insert { key, value }) => key.as_str().starts_with("shared_") || (key.as_str() == K_SCHEMA && matches!(value, LoroValue::I64(version) if *version >= crate::collaboration::SHARED_MANIFEST_FORMAT)),
            loro::JsonOpContent::Map(loro::JsonMapOp::Delete { key }) => key.as_str().starts_with("shared_"),
            _ => false,
        }
    }))
}
const C_DOCUMENTS: &str = "documents";

const K_WORKSPACE: &str = "workspace_id";
const K_NAME: &str = "name";
const K_CREATED: &str = "created_at";
const K_SCHEMA: &str = "schema_version";
const K_ICON: &str = "icon";
const K_COLOR: &str = "color";
const K_PINNED: &str = "pinned";
const K_ARCHIVED: &str = "archived";
const K_WORKSPACE_DELETED_AT: &str = "workspace_deleted_at";
const K_WORKSPACE_DELETIONS: &str = "workspace_deletions";

const K_DOC_ID: &str = "doc_id";
const K_TITLE: &str = "title";
const K_KIND: &str = "kind";
const K_MIME: &str = "mime";
/// The note document attached to a file, as its `DocumentId` storage form.
/// Written only when set: a manifest from before file notes reads back with
/// the key absent, which is what makes this additive rather than a schema
/// version bump.
const K_NOTE_DOC: &str = "note_doc";
/// Milliseconds, or absent. See [`DocumentEntry::trashed_at`].
const K_TRASHED_AT: &str = "trashed_at";
/// A display label for whoever binned it. See [`DocumentEntry::trashed_by`].
const K_TRASHED_BY: &str = "trashed_by";
/// Mergeable map keyed by a unique deletion id. Restore deletes the keys it has
/// observed, which gives delete-wins semantics to a concurrent unseen delete.
const K_DELETIONS: &str = "deletions";
const K_DELETED_AT: &str = "at";
const K_DELETED_BY: &str = "by";

/// Current authority metadata, without a potentially expensive sibling ordinal.
pub(crate) struct EntryMetadata {
    pub id: DocumentId,
    pub parent: Option<DocumentId>,
    pub title: String,
    pub kind: String,
    pub mime: Option<String>,
    pub note: Option<DocumentId>,
    pub trashed_at: Option<Timestamp>,
    pub trashed_by: Option<String>,
}

/// A workspace's manifest document.
///
/// Holds a live `LoroDoc` and an index from [`DocumentId`] to `TreeID`. The
/// index is a **cache rebuilt after every import** — a `TreeID` is `{peer,
/// counter}` and valid only inside one document, so it is never an identity and
/// never persisted.
pub struct Manifest {
    doc: LoroDoc,
    index: HashMap<DocumentId, TreeID>,
    /// The sharing identity a trusted source said this manifest belongs to
    /// (`accept_sharing`). Never read from the manifest itself; `None` keeps
    /// a shared-format manifest too new to write, as an older build sees it.
    sharing: Option<Sharing>,
}

/// The governance unit and genesis a shared manifest is stamped with, as a
/// trusted source states them.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Sharing {
    governance: String,
    genesis: String,
}

impl Manifest {
    /// Strict one-time activation reader over a captured complete document.
    /// This is deliberately separate from tolerant private indexing.
    pub(crate) fn from_activation_doc(doc: LoroDoc) -> Result<Self> {
        let manifest = Self::from_strict_doc(doc)?;
        if !manifest.compatibility().writable() || manifest.has_shared_history() {
            return Err(Error::bare(Code::Forbidden));
        }
        Ok(manifest)
    }

    /// Complete shared manifest under an independently verified receipt. The
    /// stamp is a comparison against that input, never self-asserted authority.
    pub(crate) fn from_bootstrap_doc(
        doc: LoroDoc,
        receipt: &crate::collaboration::ActivationReceipt,
    ) -> Result<Self> {
        if doc.is_shallow() {
            return Err(Error::bare(Code::CorruptState));
        }
        let mut manifest = Self::from_strict_doc(doc)?;
        if !manifest.matches_shared(receipt) {
            return Err(Error::bare(Code::Forbidden));
        }
        manifest.accept_sharing(receipt.genesis.body.governance, receipt.genesis_id)?;
        Ok(manifest)
    }

    fn from_strict_doc(doc: LoroDoc) -> Result<Self> {
        let LoroValue::Map(containers) =
            doc.with_state(|state| state.get_all_container_value_flat())
        else {
            return Err(Error::bare(Code::CorruptState));
        };
        let mut roots = std::collections::BTreeSet::new();
        for (key, _) in containers.iter() {
            let id: loro::ContainerID = key
                .as_str()
                .try_into()
                .map_err(|_| Error::bare(Code::CorruptState))?;
            if id.is_mergeable() {
                continue;
            }
            if let loro::ContainerID::Root {
                name,
                container_type,
            } = id
            {
                let expected = match name.as_str() {
                    C_META => loro::ContainerType::Map,
                    C_DOCUMENTS => loro::ContainerType::Tree,
                    _ => return Err(Error::bare(Code::CorruptState)),
                };
                if container_type != expected || !roots.insert(name.to_string()) {
                    return Err(Error::bare(Code::CorruptState));
                }
            }
        }
        let meta = doc.get_map(C_META);
        if meta
            .get(K_SCHEMA)
            .is_some_and(|value| as_i64(value).is_none())
        {
            return Err(Error::bare(Code::CorruptState));
        }
        let tree = doc.get_tree(C_DOCUMENTS);
        let mut ids = std::collections::BTreeSet::new();
        for tid in tree.nodes() {
            if tree
                .is_node_deleted(&tid)
                .map_err(|_| Error::bare(Code::CorruptState))?
            {
                continue;
            }
            let meta = tree.get_meta(tid).map_err(loro_failed)?;
            let id = meta
                .get(K_DOC_ID)
                .and_then(as_string)
                .as_deref()
                .and_then(DocumentId::parse)
                .ok_or_else(|| Error::bare(Code::CorruptState))?;
            if !ids.insert(id)
                || meta.get(K_TITLE).and_then(as_string).is_none()
                || meta.get(K_KIND).and_then(as_string).is_none()
            {
                return Err(Error::bare(Code::CorruptState));
            }
            if meta.get(K_NOTE_DOC).is_some_and(|value| {
                !matches!(value, ValueOrContainer::Value(LoroValue::Null))
                    && as_string(value)
                        .as_deref()
                        .and_then(DocumentId::parse)
                        .is_none()
            }) {
                return Err(Error::bare(Code::CorruptState));
            }
        }
        let mut manifest = Self {
            doc,
            index: HashMap::new(),
            sharing: None,
        };
        manifest.reindex();
        if manifest.entries().len() != ids.len() {
            return Err(Error::bare(Code::Forbidden));
        }
        Ok(manifest)
    }
    /// **A collaborator's change to a shared Manifest, judged.** `before` is
    /// this device's accepted Manifest, `after` the same with the change the
    /// update gate admitted. Answers the Manifest `after` describes, read with
    /// the strict reader a Join's capture uses (one node per id, every node
    /// with a readable id, title and kind, no unknown root), after refusing
    /// what the change may not do to the nodes already there:
    ///
    /// - change a node's `doc_id`, `kind` or `mime` (a document's identity,
    ///   or its type): what an honest device never writes;
    /// - add a node naming an id another node already names, live or
    ///   removed: a second node for one document would take over its row
    ///   (the lowest `TreeID` wins), and a new node for a removed id would
    ///   bring a purged document back;
    /// - remove a node, or bring a removed node back: a purge, which is not
    ///   offered in a shared workspace and does not cross (Q55);
    /// - attach a note that is not an entry of the same Manifest.
    ///
    /// `CorruptState` for what no honest device writes (the session that
    /// carried it ends); `Forbidden` for what an honest device's history can
    /// hold but this device does not accept (a purge), and when `before`
    /// itself is not a Manifest the strict reader accepts.
    pub(crate) fn judge_received(before: &LoroDoc, after: LoroDoc) -> Result<Self> {
        let crafted = |detail: &str| Error::new(Code::CorruptState, detail.to_owned());
        let purge = || {
            Error::new(
                Code::Forbidden,
                "a document deleted for good does not cross between members",
            )
        };
        Self::from_strict_doc(before.fork()).map_err(|_| {
            Error::new(
                Code::Forbidden,
                "this device's own manifest is not one a Join could read",
            )
        })?;
        let after_tree = after.get_tree(C_DOCUMENTS);
        let identity = |tree: &loro::LoroTree, tid: TreeID| -> Option<[Option<LoroValue>; 3]> {
            let LoroValue::Map(meta) = tree.get_meta(tid).ok()?.get_value() else {
                return None;
            };
            Some([K_DOC_ID, K_KIND, K_MIME].map(|key| meta.get(key).cloned()))
        };
        let before_tree = before.get_tree(C_DOCUMENTS);
        // The ids the nodes already there name: on a live node, and on a
        // removed one (a purged document's).
        let mut live = std::collections::BTreeSet::new();
        let mut removed = std::collections::BTreeSet::new();
        let mut known = std::collections::HashSet::new();
        for tid in before_tree.nodes() {
            known.insert(tid);
            let removed_before = before_tree
                .is_node_deleted(&tid)
                .map_err(|_| crafted("unreadable node"))?;
            let was = identity(&before_tree, tid);
            if let Some([Some(LoroValue::String(id)), ..]) = &was {
                if removed_before {
                    removed.insert(id.to_string());
                } else {
                    live.insert(id.to_string());
                }
            }
            let removed_after = after_tree
                .is_node_deleted(&tid)
                .map_err(|_| crafted("a node vanished from the history"))?;
            match (removed_before, removed_after) {
                (false, true) | (true, false) => return Err(purge()),
                (true, true) => continue,
                (false, false) => {}
            }
            // A live node passed the strict reader above: its id is readable.
            let was = was.ok_or_else(|| crafted("unreadable node"))?;
            if identity(&after_tree, tid).as_ref() != Some(&was) {
                return Err(crafted("a document's id, kind or type changed"));
            }
        }
        for tid in after_tree.nodes() {
            if known.contains(&tid) {
                continue;
            }
            if after_tree
                .is_node_deleted(&tid)
                .map_err(|_| crafted("unreadable node"))?
            {
                // A document created and purged before this side heard of it:
                // still a purge, which does not cross.
                return Err(purge());
            }
            let is = identity(&after_tree, tid).ok_or_else(|| crafted("unreadable node"))?;
            if let Some(LoroValue::String(id)) = &is[0] {
                if live.contains(&id.to_string()) {
                    return Err(crafted("a second node for a document's id"));
                }
                if removed.contains(&id.to_string()) {
                    return Err(Error::new(
                        Code::Forbidden,
                        "a document deleted for good cannot come back as a new entry",
                    ));
                }
            }
        }
        let after = Self::from_strict_doc(after)
            .map_err(|_| crafted("not a manifest the strict reader accepts"))?;
        let entries = after.entries();
        let ids: std::collections::HashSet<DocumentId> = entries.iter().map(|e| e.id).collect();
        if entries
            .iter()
            .filter_map(|entry| entry.note)
            .any(|note| !ids.contains(&note))
        {
            return Err(crafted("a note that is not an entry"));
        }
        Ok(after)
    }

    // ------------------------------------------------------------ lifecycle

    /// A brand-new manifest for a brand-new workspace.
    pub fn create(workspace: WorkspaceId, name: &str, at: Timestamp) -> Result<Self> {
        let doc = LoroDoc::new();
        let meta = doc.get_map(C_META);
        meta.insert(K_WORKSPACE, workspace.to_storage().as_str())
            .map_err(loro_failed)?;
        meta.insert(K_NAME, name).map_err(loro_failed)?;
        meta.insert(K_CREATED, at.millis()).map_err(loro_failed)?;
        meta.insert(K_SCHEMA, CRDT_SCHEMA_VERSION)
            .map_err(loro_failed)?;
        meta.insert(K_PINNED, false).map_err(loro_failed)?;
        meta.insert(K_ARCHIVED, false).map_err(loro_failed)?;
        meta.ensure_mergeable_map(K_WORKSPACE_DELETIONS)
            .map_err(loro_failed)?;
        doc.commit();
        Ok(Self {
            doc,
            index: HashMap::new(),
            sharing: None,
        })
    }

    pub fn from_snapshot(bytes: &[u8]) -> Result<Self> {
        let doc = LoroDoc::new();
        doc.import(bytes)
            .map_err(|e| Error::new(Code::CorruptState, format!("manifest snapshot: {e}")))?;
        let mut manifest = Self {
            doc,
            index: HashMap::new(),
            sharing: None,
        };
        manifest.reindex();
        Ok(manifest)
    }

    /// Pin this replica's Loro `PeerID`.
    ///
    /// The store's durable replica calls this from a value it keeps for the
    /// life of the install. Without it a `LoroDoc`'s peer is random **per
    /// construction — including every reload from a snapshot**, so a store that
    /// restarted a hundred times would carry a hundred peers in every version
    /// vector it ever compared or encoded.
    ///
    /// The value names a *replica*, never a person and never a machine: it is
    /// minted randomly and stored, not derived from a hostname.
    pub fn set_peer_id(&self, peer: u64) -> Result<()> {
        self.doc
            .set_peer_id(peer)
            .map_err(|e| Error::new(Code::StorageFailed, format!("set_peer_id: {e}")))
    }

    pub fn peer_id(&self) -> u64 {
        self.doc.peer_id()
    }

    /// Label every commit this manifest makes, while the returned subscription
    /// lives, with `message` as its Loro commit message.
    ///
    /// **For the commits the Store makes on behalf of an app connection** —
    /// the entry a created or extracted document gets, the registration of a
    /// workspace's system document — which carry the connection's `actor/1`
    /// attribution (`contracts/connector-attribution-v1.md`). A subscription
    /// rather than `set_next_commit_message`, deliberately: a message set on
    /// the pending transaction would survive a write refused before it made
    /// an operation, and label the next commit somebody else makes. Dropping
    /// the subscription ends it.
    pub fn attribute_commits(&self, message: &str) -> loro::Subscription {
        let message: std::sync::Arc<str> = message.into();
        self.doc.subscribe_pre_commit(Box::new(move |commit| {
            commit.modifier.set_message(&message);
            true
        }))
    }

    // ------------------------------------------------------------ transport

    /// Cheap shared handle and exact frontier for an off-thread pending capture.
    /// The caller forks/exports on its worker, never while answering UI input.
    pub fn pending_source(&self) -> (loro::LoroDoc, loro::Frontiers) {
        (self.doc.clone(), self.doc.oplog_frontiers())
    }

    pub fn export_snapshot(&self) -> Result<Vec<u8>> {
        self.doc
            .export(ExportMode::snapshot())
            .map_err(|e| Error::new(Code::StorageFailed, format!("export snapshot: {e}")))
    }

    pub fn export_all_updates(&self) -> Result<Vec<u8>> {
        self.doc
            .export(ExportMode::all_updates())
            .map_err(|e| Error::new(Code::StorageFailed, format!("export updates: {e}")))
    }

    pub fn export_updates_since(&self, from: &loro::VersionVector) -> Result<Vec<u8>> {
        self.doc
            .export(ExportMode::updates(from))
            .map_err(|e| Error::new(Code::StorageFailed, format!("export updates: {e}")))
    }

    pub fn version(&self) -> loro::VersionVector {
        self.doc.oplog_vv()
    }

    pub fn frontiers(&self) -> loro::Frontiers {
        self.doc.oplog_frontiers()
    }

    /// Apply one update. **Reindexes**, so a loop around this is quadratic —
    /// use [`Manifest::import_frames`] for a batch.
    pub fn import(&mut self, bytes: &[u8]) -> Result<()> {
        self.doc
            .import(bytes)
            .map_err(|e| Error::new(Code::CrdtRejected, format!("import: {e}")))?;
        self.reindex();
        Ok(())
    }

    /// A writable copy of this manifest under the same replica peer, for a
    /// shared workspace's Store-side edit to be made and checked before the
    /// live manifest takes it. A whole-document copy: one per edit, never per
    /// keystroke.
    pub(crate) fn fork(&self) -> Result<Self> {
        let doc = self.doc.fork();
        doc.set_peer_id(self.doc.peer_id())
            .map_err(|e| Error::new(Code::StorageFailed, format!("set_peer_id: {e}")))?;
        let mut fork = Self {
            doc,
            index: HashMap::new(),
            sharing: self.sharing.clone(),
        };
        fork.reindex();
        Ok(fork)
    }

    /// `bytes` applied to a copy of this manifest, for a shared workspace to
    /// check what an update would change before the live manifest takes it.
    /// Refuses an update whose causal ancestors are missing: Loro would park
    /// it and apply nothing, and a later frame could apply it unjournaled.
    pub(crate) fn staged(&self, bytes: &[u8]) -> Result<Self> {
        let doc = self.doc.fork();
        let status = doc
            .import(bytes)
            .map_err(|e| Error::new(Code::CrdtRejected, format!("import: {e}")))?;
        if status.pending.is_some() {
            return Err(Error::new(
                Code::CrdtRejected,
                "manifest update has missing causal ancestors",
            ));
        }
        let mut staged = Self {
            doc,
            index: HashMap::new(),
            sharing: self.sharing.clone(),
        };
        staged.reindex();
        Ok(staged)
    }

    /// The workspace-level `meta` map as a value, for comparing two states.
    pub(crate) fn meta_value(&self) -> LoroValue {
        self.doc.get_map(C_META).get_deep_value()
    }

    /// Every resource this manifest names: each entry and each file's note.
    /// The set a shared workspace keeps a descriptor for.
    pub(crate) fn resource_ids(&self) -> std::collections::BTreeSet<DocumentId> {
        self.entries()
            .into_iter()
            .flat_map(|entry| std::iter::once(entry.id).chain(entry.note))
            .collect()
    }

    /// Every resource this manifest names with the kind it is listed under:
    /// an entry under its own `kind`, a file's note under `"note"`. `None`
    /// when one id is listed under two kinds (a note link naming a page, say):
    /// the rule a Join's capture applies, which refuses to capture such a
    /// workspace, so nobody new could join it.
    pub(crate) fn listed_kinds(&self) -> Option<std::collections::BTreeMap<DocumentId, String>> {
        let mut kinds = std::collections::BTreeMap::new();
        for entry in self.entries() {
            for (id, kind) in std::iter::once((entry.id, entry.kind.as_str()))
                .chain(entry.note.map(|id| (id, "note")))
            {
                if kinds
                    .insert(id, kind.to_owned())
                    .is_some_and(|known| known != kind)
                {
                    return None;
                }
            }
        }
        Some(kinds)
    }

    /// The Cloud carrier cannot acknowledge Loro's pending-ancestor queue.
    /// Mutate/reindex only after the entire staged update applies.
    pub(crate) fn import_cloud(&mut self, bytes: &[u8]) -> Result<()> {
        crate::lifecycle::validate_cloud_import(&self.doc, bytes)?;
        self.import(bytes)
    }

    /// Apply many updates, reindexing **once**.
    ///
    /// One at a time rather than `import_batch`, deliberately: a batch import
    /// resolves the frames against each other and so cannot say which one was
    /// bad, and "which frame was bad" is the whole of a recovery report.
    pub fn import_frames(&mut self, frames: &[Vec<u8>]) -> Result<()> {
        if frames.is_empty() {
            return Ok(());
        }
        for (i, frame) in frames.iter().enumerate() {
            self.doc
                .import(frame)
                .map_err(|e| Error::new(Code::CrdtRejected, format!("frame {i}: {e}")))?;
        }
        self.reindex();
        Ok(())
    }

    /// Whether this replica already has everything in a frame, read from the
    /// frame's **header alone**.
    ///
    /// The saving is the point: deciding this without decoding the body is what
    /// keeps replaying a journal proportional to what is new rather than to
    /// what exists.
    pub fn frame_is_known(&self, frame: &[u8]) -> bool {
        match LoroDoc::decode_import_blob_meta(frame, false) {
            Ok(meta) => self.version().includes_vv(&meta.partial_end_vv),
            Err(_) => false,
        }
    }

    // ------------------------------------------------------------ meta

    pub fn workspace_id(&self) -> Option<WorkspaceId> {
        WorkspaceId::parse(&self.meta_string(K_WORKSPACE)?)
    }

    pub fn name(&self) -> Option<String> {
        self.meta_string(K_NAME)
    }

    pub fn set_name(&self, name: &str) -> Result<()> {
        self.writable()?;
        self.doc
            .get_map(C_META)
            .insert(K_NAME, name)
            .map_err(loro_failed)?;
        self.doc.commit();
        Ok(())
    }

    pub fn icon(&self) -> Option<String> {
        self.meta_string(K_ICON)
    }

    pub fn icon_state(&self) -> Option<Option<String>> {
        self.optional_meta_string(K_ICON)
    }

    pub fn color(&self) -> Option<String> {
        self.meta_string(K_COLOR)
    }

    pub fn color_state(&self) -> Option<Option<String>> {
        self.optional_meta_string(K_COLOR)
    }

    pub fn pinned(&self) -> Option<bool> {
        self.meta_bool(K_PINNED)
    }

    pub fn archived(&self) -> Option<bool> {
        self.meta_bool(K_ARCHIVED)
    }

    pub fn workspace_deleted_at(&self) -> Option<Timestamp> {
        self.workspace_deletion_state().flatten()
    }

    pub fn workspace_deletion_state(&self) -> Option<Option<Timestamp>> {
        let meta = self.doc.get_map(C_META);
        if deletion_map_at(&meta, K_WORKSPACE_DELETIONS).is_some() {
            return Some(
                active_deletions_at(&meta, K_WORKSPACE_DELETIONS)
                    .into_iter()
                    .map(|deletion| deletion.at)
                    .max_by_key(|at| at.millis()),
            );
        }
        meta.get(K_WORKSPACE_DELETED_AT)
            .map(|value| as_i64(value).map(Timestamp::from_millis))
    }

    /// Shared switcher appearance belongs to the workspace, not the device.
    /// Clearing an optional value writes explicit Null. Older absent fields
    /// remain distinguishable through `icon_state` and `color_state`.
    pub fn set_appearance(
        &self,
        icon: Option<&str>,
        color: Option<&str>,
        pinned: bool,
        archived: bool,
    ) -> Result<()> {
        self.writable()?;
        let meta = self.doc.get_map(C_META);
        set_optional_string(&meta, K_ICON, icon)?;
        set_optional_string(&meta, K_COLOR, color)?;
        meta.insert(K_PINNED, pinned).map_err(loro_failed)?;
        meta.insert(K_ARCHIVED, archived).map_err(loro_failed)?;
        self.doc.commit();
        Ok(())
    }

    /// Change the synced pin without rewriting independent appearance fields.
    pub fn set_pinned(&self, pinned: bool) -> Result<()> {
        self.writable()?;
        self.doc
            .get_map(C_META)
            .insert(K_PINNED, pinned)
            .map_err(loro_failed)?;
        self.doc.commit();
        Ok(())
    }

    /// Change lifecycle without rewriting independent appearance fields.
    pub fn set_archived(&self, archived: bool) -> Result<()> {
        self.writable()?;
        self.doc
            .get_map(C_META)
            .insert(K_ARCHIVED, archived)
            .map_err(loro_failed)?;
        self.doc.commit();
        Ok(())
    }

    pub fn set_workspace_deleted_at(&self, deleted_at: Option<Timestamp>) -> Result<()> {
        self.writable()?;
        let meta = self.doc.get_map(C_META);
        match deleted_at {
            Some(at) => {
                let deletions = meta
                    .ensure_mergeable_map(K_WORKSPACE_DELETIONS)
                    .map_err(loro_failed)?;
                let deletion = deletions
                    .ensure_mergeable_map(&uuid::Uuid::new_v4().to_string())
                    .map_err(loro_failed)?;
                deletion
                    .insert(K_DELETED_AT, at.millis())
                    .map_err(loro_failed)?;
                meta.insert(K_WORKSPACE_DELETED_AT, at.millis())
                    .map_err(loro_failed)?;
            }
            None => {
                if let Some(deletions) = deletion_map_at(&meta, K_WORKSPACE_DELETIONS) {
                    let observed: Vec<String> =
                        deletions.keys().map(|key| key.to_string()).collect();
                    for deletion in observed {
                        deletions.delete(&deletion).map_err(loro_failed)?;
                    }
                }
                meta.delete(K_WORKSPACE_DELETED_AT).map_err(loro_failed)?;
            }
        }
        self.doc.commit();
        Ok(())
    }

    pub fn created_at(&self) -> Option<Timestamp> {
        self.meta_i64(K_CREATED).map(Timestamp::from_millis)
    }

    pub fn schema_version(&self) -> Option<i64> {
        self.meta_i64(K_SCHEMA)
    }

    pub fn has_shared_history(&self) -> bool {
        shared_operations(&self.doc, &loro::VersionVector::default())
    }

    pub(crate) fn stamp_shared(
        &self,
        governance: DocumentId,
        genesis: crate::collaboration::FactId,
    ) -> Result<()> {
        self.writable()?;
        let meta = self.doc.get_map(C_META);
        meta.insert(K_SCHEMA, crate::collaboration::SHARED_MANIFEST_FORMAT)
            .map_err(loro_failed)?;
        meta.insert("shared_governance", governance.to_storage())
            .map_err(loro_failed)?;
        meta.insert("shared_genesis", genesis.key())
            .map_err(loro_failed)?;
        self.doc.commit();
        Ok(())
    }

    pub fn matches_shared(&self, receipt: &crate::collaboration::ActivationReceipt) -> bool {
        self.workspace_id() == Some(receipt.genesis.body.basis.workspace)
            && self.schema_version() == Some(crate::collaboration::SHARED_MANIFEST_FORMAT)
            && self.meta_string("shared_governance")
                == Some(receipt.genesis.body.governance.to_storage())
            && self.meta_string("shared_genesis") == Some(receipt.genesis_id.key())
    }

    /// Whether this build may write to this manifest.
    ///
    /// A document reaches an older build through *sync*, not through a file, so
    /// this is checked on open and again before any mutation — a replica can
    /// become too new while it is already open.
    pub fn compatibility(&self) -> Compatibility {
        Compatibility::of_crdt(self.schema_version())
    }

    /// **Accept this manifest as the shared manifest of a known workspace.**
    /// Activation stamps a shared manifest with a schema an older build reads
    /// as too new, so nobody writes it by accident; this build writes it only
    /// after a trusted source — the Store's own activation receipt, or what
    /// the Store states to a local client — names the sharing identity to
    /// expect. The manifest's own content never vouches for itself: a forged
    /// stamp on a private manifest stays too new. Refused unless the manifest
    /// carries exactly that stamp now; writes recheck it.
    pub fn accept_sharing(
        &mut self,
        governance: DocumentId,
        genesis: crate::collaboration::FactId,
    ) -> Result<()> {
        let sharing = Sharing {
            governance: governance.to_storage(),
            genesis: genesis.key(),
        };
        if !self.carries(&sharing) {
            return Err(Error::new(
                Code::SchemaTooNew,
                "the manifest does not carry the expected sharing stamp",
            ));
        }
        self.sharing = Some(sharing);
        Ok(())
    }

    /// Whether a write would be accepted now: a manifest this build writes,
    /// or a shared one whose accepted identity it still carries. The question
    /// every mutation asks first, for a client that has to know before it
    /// offers one — and that must stop writing when an imported update
    /// changes the stamp under an accepted identity.
    pub fn is_writable(&self) -> bool {
        self.writable().is_ok()
    }

    fn carries(&self, sharing: &Sharing) -> bool {
        self.schema_version() == Some(crate::collaboration::SHARED_MANIFEST_FORMAT)
            && self.meta_string("shared_governance").as_ref() == Some(&sharing.governance)
            && self.meta_string("shared_genesis").as_ref() == Some(&sharing.genesis)
    }

    fn writable(&self) -> Result<()> {
        match self.compatibility() {
            Compatibility::Writable => Ok(()),
            _ if self
                .sharing
                .as_ref()
                .is_some_and(|sharing| self.carries(sharing)) =>
            {
                Ok(())
            }
            c => Err(Error::new(Code::SchemaTooNew, c.to_string())),
        }
    }

    // ------------------------------------------------------------ documents

    /// Whether this manifest already publishes a document id.
    pub fn contains_document(&self, id: DocumentId) -> bool {
        self.index.contains_key(&id)
    }

    /// One current entry through the live ID index. No derived SQL projection
    /// participates in identity, parent or lifecycle authority.
    pub(crate) fn entry(&self, id: DocumentId) -> Result<Option<EntryMetadata>> {
        let Some(&tid) = self.index.get(&id) else {
            return Ok(None);
        };
        let tree = self.doc.get_tree(C_DOCUMENTS);
        if tree.is_node_deleted(&tid).map_err(loro_failed)? {
            return Ok(None);
        }
        let meta = tree.get_meta(tid).map_err(loro_failed)?;
        let invalid = || {
            Error::new(
                Code::CorruptState,
                "manifest entry has invalid identity or parent",
            )
        };
        if meta
            .get(K_DOC_ID)
            .and_then(as_string)
            .as_deref()
            .and_then(DocumentId::parse)
            != Some(id)
        {
            return Err(invalid());
        }
        let parent = match tree.parent(tid) {
            Some(TreeParentId::Root) => None,
            Some(TreeParentId::Node(parent)) => {
                let parent_meta = tree.get_meta(parent).map_err(loro_failed)?;
                let pid = parent_meta
                    .get(K_DOC_ID)
                    .and_then(as_string)
                    .as_deref()
                    .and_then(DocumentId::parse)
                    .ok_or_else(invalid)?;
                if self.index.get(&pid) != Some(&parent) {
                    return Err(invalid());
                }
                Some(pid)
            }
            _ => return Err(invalid()),
        };
        let (trashed_at, trashed_by) = trash_state(&meta);
        Ok(Some(EntryMetadata {
            id,
            parent,
            title: meta.get(K_TITLE).and_then(as_string).unwrap_or_default(),
            kind: meta.get(K_KIND).and_then(as_string).unwrap_or_default(),
            mime: meta.get(K_MIME).and_then(as_string),
            note: meta
                .get(K_NOTE_DOC)
                .and_then(as_string)
                .as_deref()
                .and_then(DocumentId::parse),
            trashed_at,
            trashed_by,
        }))
    }

    /// Register a document. Appended under `parent`, or at the root.
    pub fn add_document(
        &mut self,
        id: DocumentId,
        title: &str,
        kind: &str,
        parent: Option<DocumentId>,
    ) -> Result<()> {
        self.add_document_at(id, title, kind, parent, None)
    }

    /// Register a document **at a position among its siblings**.
    ///
    /// `None` appends, which is what [`add_document`](Self::add_document) is.
    /// The index counts children of `parent` — trashed ones included, since the
    /// trash is a stamp rather than a second tree — so it is the coordinate
    /// [`move_document`](Self::move_document) and `DocumentEntry::ordinal`
    /// already speak.
    ///
    /// **Past the end is the end.** A new page below the last one is an
    /// ordinary request; `mov_to` refuses an index past the length, so the
    /// clamp is here rather than at each caller.
    ///
    /// Created and then moved rather than created in place: one `commit` covers
    /// both, so a subscriber sees the document arrive where it belongs and
    /// never at the end first.
    pub fn add_document_at(
        &mut self,
        id: DocumentId,
        title: &str,
        kind: &str,
        parent: Option<DocumentId>,
        index: Option<usize>,
    ) -> Result<()> {
        self.add_document_at_with_mime(id, title, kind, None, parent, index)
    }

    /// Register a document and optional listing metadata used by file rows.
    pub fn add_document_at_with_mime(
        &mut self,
        id: DocumentId,
        title: &str,
        kind: &str,
        mime: Option<&str>,
        parent: Option<DocumentId>,
        index: Option<usize>,
    ) -> Result<()> {
        self.add_document_at_with_mime_and_trash(id, title, kind, mime, parent, index, None)
    }

    /// Register a document and, when supplied, stamp it as trashed in the same
    /// manifest update. Import observers therefore see a born-trashed row,
    /// never a live row followed by a second trash publication.
    #[allow(clippy::too_many_arguments)]
    pub fn add_document_at_with_mime_and_trash(
        &mut self,
        id: DocumentId,
        title: &str,
        kind: &str,
        mime: Option<&str>,
        parent: Option<DocumentId>,
        index: Option<usize>,
        trashed_at: Option<Timestamp>,
    ) -> Result<()> {
        self.writable()?;
        if self.index.contains_key(&id) {
            return Err(Error::new(Code::DocumentExists, "already in this manifest"));
        }
        let under = self.parent_of(parent)?;
        let tree = self.doc.get_tree(C_DOCUMENTS);
        let tid = tree.create(under).map_err(loro_failed)?;
        let meta = tree.get_meta(tid).map_err(loro_failed)?;
        meta.insert(K_DOC_ID, id.to_storage().as_str())
            .map_err(loro_failed)?;
        meta.insert(K_TITLE, title).map_err(loro_failed)?;
        meta.insert(K_KIND, kind).map_err(loro_failed)?;
        if let Some(mime) = mime {
            meta.insert(K_MIME, mime).map_err(loro_failed)?;
        }
        if let Some(at) = trashed_at {
            let deletions = meta
                .ensure_mergeable_map(K_DELETIONS)
                .map_err(loro_failed)?;
            let deletion = deletions
                .ensure_mergeable_map(&uuid::Uuid::new_v4().to_string())
                .map_err(loro_failed)?;
            deletion
                .insert(K_DELETED_AT, at.millis())
                .map_err(loro_failed)?;
            self.doc
                .get_map(C_META)
                .insert(
                    K_SCHEMA,
                    self.schema_version()
                        .unwrap_or(CRDT_SCHEMA_VERSION)
                        .max(CRDT_SCHEMA_VERSION),
                )
                .map_err(loro_failed)?;
            write_trash_hint(&meta, active_deletions(&meta))?;
        }
        if let Some(index) = index {
            // It is already the last child, so the length counts it — and an
            // index of `len` is where it already is.
            let last = tree.children_num(under).unwrap_or(0).saturating_sub(1);
            tree.mov_to(tid, under, index.min(last))
                .map_err(loro_failed)?;
        }
        self.doc.commit();
        self.index.insert(id, tid);
        Ok(())
    }

    /// Rename a document. Last writer wins — see the module docs.
    pub fn rename_document(&mut self, id: DocumentId, title: &str) -> Result<()> {
        self.writable()?;
        let meta = self.meta_of(id)?;
        meta.insert(K_TITLE, title).map_err(loro_failed)?;
        self.doc.commit();
        Ok(())
    }

    /// Attach a note document to a file, or detach it with `None`.
    ///
    /// The link lives on the *file's* meta; the note is an ordinary manifest
    /// entry registered as the file's child, so trash and purge already follow
    /// it. Clearing deletes the key rather than writing a null, so a manifest
    /// that never had a note and one that lost it are byte-identical.
    pub fn set_note(&mut self, id: DocumentId, note: Option<DocumentId>) -> Result<()> {
        self.writable()?;
        let meta = self.meta_of(id)?;
        match note {
            Some(note) => meta
                .insert(K_NOTE_DOC, note.to_storage().as_str())
                .map_err(loro_failed)?,
            None => meta.delete(K_NOTE_DOC).map_err(loro_failed)?,
        }
        self.doc.commit();
        Ok(())
    }

    /// The note attached to a document, when it has one. `DocumentNotFound`
    /// for an id the manifest does not hold, exactly as a rename would report.
    pub fn note_of(&self, id: DocumentId) -> Result<Option<DocumentId>> {
        let meta = self.meta_of(id)?;
        Ok(meta
            .get(K_NOTE_DOC)
            .and_then(as_string)
            .as_deref()
            .and_then(DocumentId::parse))
    }

    /// The kind token a document is registered under, without walking the
    /// tree: one index lookup and one meta read. `None` for an id this
    /// manifest does not hold, and for an entry written with no kind.
    ///
    /// The store never interprets the token; this is for the two places a
    /// host has told it to (the file a note may attach to, the kinds whose
    /// history is not captured).
    pub fn kind_of(&self, id: DocumentId) -> Option<String> {
        self.meta_of(id).ok()?.get(K_KIND).and_then(as_string)
    }

    /// Move a document under a new parent, at a position among its siblings.
    pub fn move_document(
        &mut self,
        id: DocumentId,
        parent: Option<DocumentId>,
        index: usize,
    ) -> Result<()> {
        self.writable()?;
        if parent == Some(id) {
            return Err(Error::new(
                Code::InvalidRequest,
                "a document cannot parent itself",
            ));
        }
        if let Some(p) = parent
            && self.ancestors(p)?.contains(&id)
        {
            return Err(Error::new(
                Code::InvalidRequest,
                "that move would put a document inside its own subtree",
            ));
        }
        let tid = self.tree_id(id)?;
        let under = self.parent_of(parent)?;
        self.doc
            .get_tree(C_DOCUMENTS)
            .mov_to(tid, under, index)
            .map_err(loro_failed)?;
        self.doc.commit();
        Ok(())
    }

    /// Put a document in the trash, and take it out again.
    ///
    /// **This is what *delete* means here** ([ADR-69](../../../docs/decisions/ADR-051-075.md#adr-69--trashing-a-document-is-a-move-into-a-hidden-library-node-and-nothing-ever-purges-it)):
    /// the entry stays, the bytes stay, and only [`trashed_at`] changes. Losing
    /// content is the one unrecoverable bug, so the button labelled *Move to
    /// trash* must not be able to cause it.
    ///
    /// **A trashed parent takes its subtree with it, and does so by
    /// inheritance rather than by marking each one.** A caller asks
    /// [`is_trashed`] rather than reading the field, so restoring the parent
    /// restores the lot — and a child that was trashed *on its own* before its
    /// parent went keeps its own stamp and stays in the bin when the parent
    /// comes back. Stamping the subtree instead would lose that distinction and
    /// would need every descendant rewritten on both operations.
    ///
    /// The counterpart that really destroys is [`remove_document`], and it is
    /// reached only by *Empty trash*.
    ///
    /// [`trashed_at`]: crate::model::DocumentEntry::trashed_at
    /// [`is_trashed`]: Self::is_trashed
    /// [`remove_document`]: Self::remove_document
    pub fn trash_document(
        &mut self,
        id: DocumentId,
        at: Timestamp,
        by: Option<&str>,
    ) -> Result<()> {
        self.writable()?;
        let meta = self.meta_of(id)?;
        let deletions = meta
            .ensure_mergeable_map(K_DELETIONS)
            .map_err(loro_failed)?;
        let deletion = deletions
            .ensure_mergeable_map(&uuid::Uuid::new_v4().to_string())
            .map_err(loro_failed)?;
        deletion
            .insert(K_DELETED_AT, at.millis())
            .map_err(loro_failed)?;
        if let Some(who) = by {
            deletion.insert(K_DELETED_BY, who).map_err(loro_failed)?;
        }
        self.doc
            .get_map(C_META)
            .insert(
                K_SCHEMA,
                self.schema_version()
                    .unwrap_or(CRDT_SCHEMA_VERSION)
                    .max(CRDT_SCHEMA_VERSION),
            )
            .map_err(loro_failed)?;
        write_trash_hint(&meta, active_deletions(&meta))?;
        self.doc.commit();
        Ok(())
    }

    /// Take a document out of the trash.
    ///
    /// If its parent is still in the bin, first detach it to the workspace
    /// root. Restore is an explicit request for this document to become live;
    /// leaving it beneath a trashed ancestor would report success while keeping
    /// it invisible, and a saved copy beside it would inherit the same state.
    pub fn restore_document(&mut self, id: DocumentId) -> Result<()> {
        self.writable()?;
        let entries = self.entries();
        let inherited = entries
            .iter()
            .find(|entry| entry.id == id)
            .and_then(|entry| entry.parent)
            .is_some_and(|parent| self.is_trashed(parent));
        if inherited {
            let root_end = entries
                .iter()
                .filter(|entry| entry.id != id && entry.parent.is_none())
                .count();
            self.move_document(id, None, root_end)?;
        }
        let meta = self.meta_of(id)?;
        if let Some(deletions) = deletion_map(&meta) {
            let observed: Vec<String> = deletions.keys().map(|key| key.to_string()).collect();
            for deletion in observed {
                deletions.delete(&deletion).map_err(loro_failed)?;
            }
        } else {
            // A v1 manifest has only the legacy register. Clearing it preserves
            // the old behavior and the first subsequent delete upgrades the
            // manifest to the observed-remove representation.
            meta.delete(K_TRASHED_AT).map_err(loro_failed)?;
            meta.delete(K_TRASHED_BY).map_err(loro_failed)?;
        }
        self.doc
            .get_map(C_META)
            .insert(
                K_SCHEMA,
                self.schema_version()
                    .unwrap_or(CRDT_SCHEMA_VERSION)
                    .max(CRDT_SCHEMA_VERSION),
            )
            .map_err(loro_failed)?;
        write_trash_hint(&meta, active_deletions(&meta))?;
        self.doc.commit();
        Ok(())
    }

    /// O(1) lookup of one document's current title via the manifest index.
    pub fn title_of(&self, id: DocumentId) -> Option<String> {
        let tid = *self.index.get(&id)?;
        let tree = self.doc.get_tree(C_DOCUMENTS);
        if tree.is_node_deleted(&tid).unwrap_or(false) {
            return None;
        }
        let meta = tree.get_meta(tid).ok()?;
        Some(meta.get(K_TITLE).and_then(as_string).unwrap_or_default())
    }

    /// Whether this document is in the trash — **its own stamp, or any
    /// ancestor's**.
    ///
    /// The inheritance lives here rather than in every caller, because every
    /// caller getting it right is not a thing that happens: `entries()` reports
    /// the raw field, and *this* is the question a listing actually asks.
    ///
    /// Walks only the document's own parent chain via `self.index` (O(depth))
    /// rather than materializing every entry in the workspace.
    pub fn is_trashed(&self, id: DocumentId) -> bool {
        let Some(mut cur) = self.index.get(&id).copied() else {
            return false;
        };
        let tree = self.doc.get_tree(C_DOCUMENTS);
        let mut trashed = false;
        // Bounded by the index size so a cyclic parent chain cannot spin.
        for _ in 0..self.index.len().saturating_add(1) {
            if tree.is_node_deleted(&cur).unwrap_or(false) {
                return false;
            }
            let Ok(meta) = tree.get_meta(cur) else {
                return false;
            };
            let Some(cur_id) = meta
                .get(K_DOC_ID)
                .and_then(as_string)
                .as_deref()
                .and_then(DocumentId::parse)
            else {
                return false;
            };
            if self.index.get(&cur_id) != Some(&cur) {
                return false;
            }
            if trash_state(&meta).0.is_some() {
                trashed = true;
            }
            match tree.parent(cur) {
                Some(TreeParentId::Node(parent)) => cur = parent,
                _ => return trashed,
            }
        }
        false
    }

    /// Remove a document **and its subtree** from the manifest.
    ///
    /// This unregisters it; it does not delete its bytes. Reclaiming those is
    /// the persistence layer's decision, and keeping the two separate is what
    /// makes an accidental unregister recoverable.
    pub fn remove_document(&mut self, id: DocumentId) -> Result<Vec<DocumentId>> {
        self.writable()?;
        let tid = self.tree_id(id)?;
        let mut removed = self.subtree(tid);
        removed.push(id);
        self.doc
            .get_tree(C_DOCUMENTS)
            .delete(tid)
            .map_err(loro_failed)?;
        self.doc.commit();
        self.reindex();
        Ok(removed)
    }

    /// Re-identify one already validated hidden leaf in the staged private
    /// manifest. Its place and any inherited Trash state are preserved.
    pub(crate) fn replace_reading_for_activation(
        &mut self,
        old: DocumentId,
        new: DocumentId,
    ) -> Result<()> {
        self.writable()?;
        if self.resource_ids().contains(&new) {
            return Err(Error::bare(Code::DocumentExists));
        }
        self.meta_of(old)?
            .insert(K_DOC_ID, new.to_storage())
            .map_err(loro_failed)?;
        self.doc.commit();
        self.reindex();
        Ok(())
    }

    pub fn contains(&self, id: DocumentId) -> bool {
        self.index.contains_key(&id)
    }

    /// One document's title, by its id, without walking the tree: `None`
    /// when the manifest does not list it, an empty string when it has none.
    pub fn title(&self, id: DocumentId) -> Option<String> {
        let meta = self.meta_of(id).ok()?;
        Some(meta.get(K_TITLE).and_then(as_string).unwrap_or_default())
    }

    /// Every document, in tree order, as the rows the SQL mirror holds.
    ///
    /// This is the whole reason the manifest exists: a listing that costs one
    /// walk of a small tree rather than opening every document in the
    /// workspace.
    pub fn entries(&self) -> Vec<DocumentEntry> {
        let tree = self.doc.get_tree(C_DOCUMENTS);
        let mut out = Vec::new();
        self.collect(&tree, TreeParentId::Root, None, &mut out);
        out
    }

    /// Every document split into live and trashed listings, in tree order.
    ///
    /// Trash is inherited from a parent, so classifying one row at a time with
    /// [`is_trashed`](Self::is_trashed) turns a listing into a quadratic walk.
    /// Carrying the inherited state down the tree answers both listings in one
    /// pass instead.
    pub fn partitioned_entries(&self) -> (Vec<DocumentEntry>, Vec<DocumentEntry>) {
        let tree = self.doc.get_tree(C_DOCUMENTS);
        let mut live = Vec::new();
        let mut trashed = Vec::new();
        self.collect_partitioned(
            &tree,
            TreeParentId::Root,
            None,
            false,
            &mut live,
            &mut trashed,
        );
        (live, trashed)
    }

    fn collect(
        &self,
        tree: &loro::LoroTree,
        under: TreeParentId,
        parent: Option<DocumentId>,
        out: &mut Vec<DocumentEntry>,
    ) {
        let children = tree.children(under).unwrap_or_default();
        for (ordinal, tid) in children.into_iter().enumerate() {
            if tree.is_node_deleted(&tid).unwrap_or(false) {
                continue;
            }
            let Ok(meta) = tree.get_meta(tid) else {
                continue;
            };
            let Some(id) = meta
                .get(K_DOC_ID)
                .and_then(as_string)
                .as_deref()
                .and_then(DocumentId::parse)
            else {
                // A node with no readable id is not addressable and cannot be
                // reported. Skipped rather than fatal: one malformed row must
                // not make a workspace unlistable.
                continue;
            };
            // A duplicate id would produce two rows for one document. The
            // index already picked a winner; anything else is a stray.
            if self.index.get(&id) != Some(&tid) {
                continue;
            }
            let (trashed_at, trashed_by) = trash_state(&meta);
            out.push(DocumentEntry {
                id,
                parent,
                ordinal: ordinal as u32,
                title: meta.get(K_TITLE).and_then(as_string).unwrap_or_default(),
                kind: meta.get(K_KIND).and_then(as_string).unwrap_or_default(),
                mime: meta.get(K_MIME).and_then(as_string),
                note: meta
                    .get(K_NOTE_DOC)
                    .and_then(as_string)
                    .as_deref()
                    .and_then(DocumentId::parse),
                // **Reported, not filtered.** One walk serves both the listing
                // and the trash; a `collect` that dropped trashed rows would
                // leave the bin unlistable and its children unreachable.
                trashed_at,
                trashed_by,
            });
            self.collect(tree, TreeParentId::Node(tid), Some(id), out);
        }
    }

    fn collect_partitioned(
        &self,
        tree: &loro::LoroTree,
        under: TreeParentId,
        parent: Option<DocumentId>,
        ancestor_trashed: bool,
        live: &mut Vec<DocumentEntry>,
        trashed: &mut Vec<DocumentEntry>,
    ) {
        let children = tree.children(under).unwrap_or_default();
        for (ordinal, tid) in children.into_iter().enumerate() {
            if tree.is_node_deleted(&tid).unwrap_or(false) {
                continue;
            }
            let Ok(meta) = tree.get_meta(tid) else {
                continue;
            };
            let Some(id) = meta
                .get(K_DOC_ID)
                .and_then(as_string)
                .as_deref()
                .and_then(DocumentId::parse)
            else {
                continue;
            };
            if self.index.get(&id) != Some(&tid) {
                continue;
            }
            let (trashed_at, trashed_by) = trash_state(&meta);
            let entry = DocumentEntry {
                id,
                parent,
                ordinal: ordinal as u32,
                title: meta.get(K_TITLE).and_then(as_string).unwrap_or_default(),
                kind: meta.get(K_KIND).and_then(as_string).unwrap_or_default(),
                mime: meta.get(K_MIME).and_then(as_string),
                note: meta
                    .get(K_NOTE_DOC)
                    .and_then(as_string)
                    .as_deref()
                    .and_then(DocumentId::parse),
                trashed_at,
                trashed_by,
            };
            let entry_trashed = ancestor_trashed || entry.trashed_at.is_some();
            if entry_trashed {
                trashed.push(entry);
            } else {
                live.push(entry);
            }
            self.collect_partitioned(
                tree,
                TreeParentId::Node(tid),
                Some(id),
                entry_trashed,
                live,
                trashed,
            );
        }
    }

    // ------------------------------------------------------------ internals

    /// Rebuild [`DocumentId`] → `TreeID` from the tree.
    ///
    /// Runs after every import because a remote change can create, move or
    /// delete a node, and a `TreeID` from before is not a stable handle. Where
    /// two nodes claim one `DocumentId` — possible, since there is no mergeable
    /// `LoroTree::create` — the **lowest `TreeID` wins**, which every replica
    /// computes identically, so they agree without exchanging anything.
    fn reindex(&mut self) {
        let tree = self.doc.get_tree(C_DOCUMENTS);
        let mut index: HashMap<DocumentId, TreeID> = HashMap::new();
        for tid in tree.nodes() {
            if tree.is_node_deleted(&tid).unwrap_or(false) {
                continue;
            }
            let Ok(meta) = tree.get_meta(tid) else {
                continue;
            };
            let Some(id) = meta
                .get(K_DOC_ID)
                .and_then(as_string)
                .as_deref()
                .and_then(DocumentId::parse)
            else {
                continue;
            };
            index
                .entry(id)
                .and_modify(|winner| {
                    if tid < *winner {
                        *winner = tid;
                    }
                })
                .or_insert(tid);
        }
        self.index = index;
    }

    fn tree_id(&self, id: DocumentId) -> Result<TreeID> {
        self.index
            .get(&id)
            .copied()
            .ok_or_else(|| Error::new(Code::DocumentNotFound, "not in this manifest"))
    }

    fn meta_of(&self, id: DocumentId) -> Result<LoroMap> {
        self.doc
            .get_tree(C_DOCUMENTS)
            .get_meta(self.tree_id(id)?)
            .map_err(loro_failed)
    }

    fn parent_of(&self, parent: Option<DocumentId>) -> Result<TreeParentId> {
        match parent {
            None => Ok(TreeParentId::Root),
            Some(p) => Ok(TreeParentId::Node(self.tree_id(p)?)),
        }
    }

    fn ancestors(&self, id: DocumentId) -> Result<Vec<DocumentId>> {
        let tree = self.doc.get_tree(C_DOCUMENTS);
        let mut out = Vec::new();
        let mut cur = self.tree_id(id)?;
        while let Some(TreeParentId::Node(p)) = tree.parent(cur) {
            if let Ok(meta) = tree.get_meta(p)
                && let Some(pid) = meta
                    .get(K_DOC_ID)
                    .and_then(as_string)
                    .as_deref()
                    .and_then(DocumentId::parse)
            {
                out.push(pid);
            }
            cur = p;
        }
        Ok(out)
    }

    fn subtree(&self, tid: TreeID) -> Vec<DocumentId> {
        let tree = self.doc.get_tree(C_DOCUMENTS);
        let mut out = Vec::new();
        let mut stack = vec![tid];
        while let Some(cur) = stack.pop() {
            for child in tree.children(TreeParentId::Node(cur)).unwrap_or_default() {
                if tree.is_node_deleted(&child).unwrap_or(false) {
                    continue;
                }
                if let Ok(meta) = tree.get_meta(child)
                    && let Some(id) = meta
                        .get(K_DOC_ID)
                        .and_then(as_string)
                        .as_deref()
                        .and_then(DocumentId::parse)
                {
                    out.push(id);
                }
                stack.push(child);
            }
        }
        out
    }

    fn meta_string(&self, key: &str) -> Option<String> {
        self.doc.get_map(C_META).get(key).and_then(as_string)
    }

    fn meta_i64(&self, key: &str) -> Option<i64> {
        self.doc.get_map(C_META).get(key).and_then(as_i64)
    }

    fn meta_bool(&self, key: &str) -> Option<bool> {
        let ValueOrContainer::Value(LoroValue::Bool(value)) = self.doc.get_map(C_META).get(key)?
        else {
            return None;
        };
        Some(value)
    }

    fn optional_meta_string(&self, key: &str) -> Option<Option<String>> {
        match self.doc.get_map(C_META).get(key)? {
            ValueOrContainer::Value(LoroValue::Null) => Some(None),
            ValueOrContainer::Value(LoroValue::String(value)) => Some(Some(value.to_string())),
            _ => None,
        }
    }
}

#[derive(Clone)]
struct ActiveDeletion {
    at: Timestamp,
    by: Option<String>,
}

fn set_optional_string(map: &LoroMap, key: &str, value: Option<&str>) -> Result<()> {
    match value {
        Some(value) => map.insert(key, value).map_err(loro_failed)?,
        None => map.insert(key, LoroValue::Null).map_err(loro_failed)?,
    }
    Ok(())
}

fn deletion_map(meta: &LoroMap) -> Option<LoroMap> {
    deletion_map_at(meta, K_DELETIONS)
}

fn deletion_map_at(meta: &LoroMap, key: &str) -> Option<LoroMap> {
    let ValueOrContainer::Container(container) = meta.get(key)? else {
        return None;
    };
    container.into_map().ok()
}

fn active_deletions(meta: &LoroMap) -> Vec<ActiveDeletion> {
    active_deletions_at(meta, K_DELETIONS)
}

fn active_deletions_at(meta: &LoroMap, key: &str) -> Vec<ActiveDeletion> {
    let Some(deletions) = deletion_map_at(meta, key) else {
        return Vec::new();
    };
    deletions
        .keys()
        .filter_map(|key| {
            let ValueOrContainer::Container(container) = deletions.get(&key)? else {
                return None;
            };
            let record = container.into_map().ok()?;
            Some(ActiveDeletion {
                at: Timestamp::from_millis(record.get(K_DELETED_AT).and_then(as_i64)?),
                by: record.get(K_DELETED_BY).and_then(as_string),
            })
        })
        .collect()
}

fn trash_state(meta: &LoroMap) -> (Option<Timestamp>, Option<String>) {
    if deletion_map(meta).is_some() {
        return active_deletions(meta)
            .into_iter()
            .max_by_key(|deletion| deletion.at.millis())
            .map_or((None, None), |deletion| (Some(deletion.at), deletion.by));
    }
    (
        meta.get(K_TRASHED_AT)
            .and_then(as_i64)
            .map(Timestamp::from_millis),
        meta.get(K_TRASHED_BY).and_then(as_string),
    )
}

fn write_trash_hint(meta: &LoroMap, deletions: Vec<ActiveDeletion>) -> Result<()> {
    if let Some(deletion) = deletions
        .into_iter()
        .max_by_key(|deletion| deletion.at.millis())
    {
        meta.insert(K_TRASHED_AT, deletion.at.millis())
            .map_err(loro_failed)?;
        match deletion.by {
            Some(who) => meta.insert(K_TRASHED_BY, who).map_err(loro_failed)?,
            None => meta.delete(K_TRASHED_BY).map_err(loro_failed)?,
        }
    } else {
        meta.delete(K_TRASHED_AT).map_err(loro_failed)?;
        meta.delete(K_TRASHED_BY).map_err(loro_failed)?;
    }
    Ok(())
}

fn as_string(v: ValueOrContainer) -> Option<String> {
    match v.as_value()? {
        LoroValue::String(s) => Some(s.to_string()),
        _ => None,
    }
}

fn as_i64(v: ValueOrContainer) -> Option<i64> {
    match v.as_value()? {
        LoroValue::I64(i) => Some(*i),
        _ => None,
    }
}

fn loro_failed(e: impl std::fmt::Display) -> Error {
    Error::new(Code::StorageFailed, e.to_string())
}

#[cfg(test)]
mod tests;
