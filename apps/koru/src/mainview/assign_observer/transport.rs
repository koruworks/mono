// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_ai_core::{
    ChatId,
    bots::{
        assignment::OriginCursor,
        references::{MAX_REFERENCE_TARGETS, ReferenceTarget},
    },
};
use koru_api_client::bot_threads::{Command, Response};

pub(super) trait Transport {
    fn origins(
        &self,
        key: Key,
        after: Option<OriginCursor>,
    ) -> Option<(Vec<OriginCursor>, Option<OriginCursor>)>;
    fn read(&self, key: Key, from: Option<VersionVector>) -> Option<(Vec<u8>, u64)>;
    fn report(&self, thread: Uuid, present: bool, seq: u64) -> Option<()>;
}

/// Ordinary Store discovery carries no bots.manage grant. Keep the two
/// sessions separate, just as the Bot tab and document editor do.
struct Gateway<'a> {
    bots: &'a Client,
    store: &'a Client,
}

impl Transport for Gateway<'_> {
    fn origins(
        &self,
        (workspace, document): Key,
        after: Option<OriginCursor>,
    ) -> Option<(Vec<OriginCursor>, Option<OriginCursor>)> {
        match self
            .bots
            .ai()
            .bot_thread(&Command::AssignmentOrigins {
                workspace_id: workspace.as_uuid(),
                document_id: document.as_uuid(),
                after,
            })
            .ok()?
        {
            Response::AssignmentOrigins { items, next } => Some((items, next)),
            _ => None,
        }
    }

    fn read(
        &self,
        (workspace, document): Key,
        from: Option<VersionVector>,
    ) -> Option<(Vec<u8>, u64)> {
        use koru_store_core::ids::{DocumentId, WorkspaceId};
        let workspace = WorkspaceId::from_uuid(workspace.as_uuid());
        let document = DocumentId::from_uuid(document.as_uuid());
        match from {
            Some(v) => self
                .store
                .store()
                .updates_since_with_seq(workspace, document, &v.encode()),
            None => self.store.store().snapshot_with_seq(workspace, document),
        }
        .ok()
    }

    fn report(&self, id: Uuid, present: bool, seq: u64) -> Option<()> {
        let thread = ChatId::from_uuid(id);
        match self
            .bots
            .ai()
            .bot_thread(&Command::ReconcileOriginLink {
                thread,
                observed_present: present,
                store_doc_rev: seq,
            })
            .ok()?
        {
            Response::OriginLink { thread: actual, .. } if actual == thread => Some(()),
            _ => None,
        }
    }
}

/// Moved into the single worker for a read, then returned to the window.
/// There is no lock that could block the event loop on Store or the engine.
#[derive(Default)]
pub(super) struct Replica {
    pub origins: HashMap<Uuid, Option<NodeId>>,
    doc: Option<AssignmentReplica>,
    last_reported: HashMap<Uuid, (bool, u64)>,
}

impl Replica {
    pub fn reconcile(&mut self, api: &impl Transport, key: Key, flight: &InFlight) -> Option<()> {
        if flight.discover {
            let mut origins = HashMap::new();
            let mut cursor = None;
            loop {
                let (page, next) = api.origins(key, cursor)?;
                for origin in page {
                    if origins
                        .insert(origin.thread, origin.node_id.map(NodeId::from_uuid))
                        .is_some()
                    {
                        return None;
                    }
                }
                if next.is_none() {
                    break;
                }
                if next == cursor {
                    return None;
                }
                cursor = next;
            }
            self.origins = origins;
        }
        if self.origins.is_empty() {
            self.doc = None;
            return Some(());
        }
        let (bytes, mut seq) = api.read(key, self.doc.as_ref().map(AssignmentReplica::version))?;
        if let Some(doc) = self.doc.as_mut() {
            if doc.advance(&bytes).is_err() {
                self.doc = None;
                let (bytes, rev) = api.read(key, None)?;
                seq = rev;
                self.doc = Some(AssignmentReplica::seed(&bytes).ok()?);
            }
        } else {
            self.doc = Some(AssignmentReplica::seed(&bytes).ok()?);
        }
        if seq == 0 {
            return None;
        }
        let doc = self.doc.as_ref()?;
        let mut ok = true;
        for (&thread, &origin) in &self.origins {
            if !flight.launch_all && !flight.launch_origins.contains(&thread) {
                continue;
            }
            let present = doc.present(origin, thread);
            if self.last_reported.get(&thread) == Some(&(present, seq)) {
                continue;
            }
            if api.report(thread, present, seq).is_some() {
                self.last_reported.insert(thread, (present, seq));
            } else {
                ok = false
            }
        }
        ok.then_some(())
    }
}

pub(super) struct StatusJob {
    pub stamp: Stamp,
    pub threads: Vec<Uuid>,
    pub previous: Option<Revision>,
}

type StatusReply = (Stamp, Option<Revision>, Option<Vec<ReferenceSummary>>);

/// An authorization failure for one conversation rejects the entire batch.
/// Isolate missing or inaccessible targets, keeping their fallback labels
/// without showing any guessed status. A transport failure never fans out.
pub(super) fn resolve(
    batch: &[Uuid],
    fetch: &mut impl FnMut(&[Uuid]) -> Result<Vec<ReferenceSummary>, bool>,
    all: &mut Vec<ReferenceSummary>,
) -> Option<()> {
    match fetch(batch) {
        Ok(items) => all.extend(items),
        Err(true) => return None,
        Err(false) if batch.len() > 1 => {
            let (left, right) = batch.split_at(batch.len() / 2);
            resolve(left, fetch, all)?;
            resolve(right, fetch, all)?;
        }
        Err(false) => {}
    }
    Some(())
}

impl StatusJob {
    fn run(self, api: &Client) -> StatusReply {
        let revision = api.assignment_status().ok().flatten();
        if revision.is_none() {
            return (self.stamp, None, Some(Vec::new()));
        }
        if revision == self.previous {
            return (self.stamp, revision, None);
        }
        let mut all = Vec::new();
        let mut fetch = |batch: &[Uuid]| {
            let targets = batch
                .iter()
                .map(|id| ReferenceTarget::Conversation {
                    thread: ChatId::from_uuid(*id),
                })
                .collect();
            match api
                .ai()
                .bot_thread(&Command::ReferenceSummaries { targets })
            {
                Ok(Response::ReferenceSummaries { items }) => Ok(items),
                Ok(_) => Err(true),
                Err(error) => Err(error.retryable || error.code == "unauthenticated"),
            }
        };
        for batch in self.threads.chunks(MAX_REFERENCE_TARGETS) {
            if resolve(batch, &mut fetch, &mut all).is_none() {
                return (self.stamp, None, Some(all));
            }
        }
        (self.stamp, revision, Some(all))
    }
}

pub(super) struct Work {
    pub client: Client,
    pub read: Option<(Key, InFlight, Replica)>,
    pub status: Option<StatusJob>,
}

pub(super) struct Reply {
    pub read: Option<(Key, InFlight, Replica, bool)>,
    pub status: Option<StatusReply>,
}

pub(super) struct Worker {
    pub tx: std::sync::mpsc::SyncSender<Work>,
    pub rx: std::sync::mpsc::Receiver<Reply>,
}

impl Worker {
    pub fn spawn() -> Option<Self> {
        // Never request a grant from the real Agent in an application test.
        if cfg!(test) {
            return None;
        }
        let (tx, jobs) = std::sync::mpsc::sync_channel::<Work>(1);
        let (results, rx) = std::sync::mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("assignment-observer".into())
            .spawn(move || {
                let root = crate::search::gateway_root();
                let mut session = None;
                while let Ok(job) = jobs.recv() {
                    if session.is_none() {
                        session = crate::bots::link::connect(root.as_deref());
                    }
                    let read = job.read.map(|(key, flight, mut replica)| {
                        let ok = session.as_ref().is_some_and(|bots| {
                            replica
                                .reconcile(
                                    &Gateway {
                                        bots,
                                        store: &job.client,
                                    },
                                    key,
                                    &flight,
                                )
                                .is_some()
                        });
                        (key, flight, replica, ok)
                    });
                    let status = job.status.map(|s| match session.as_ref() {
                        Some(api) => s.run(api),
                        None => (s.stamp, None, Some(Vec::new())),
                    });
                    if read.as_ref().is_some_and(|r| !r.3)
                        || status.as_ref().is_some_and(|s| s.1.is_none())
                    {
                        session = None;
                    }
                    if results.send(Reply { read, status }).is_err() {
                        break;
                    }
                }
            })
            .ok()?;
        Some(Self { tx, rx })
    }
}
