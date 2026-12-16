// SPDX-License-Identifier: MPL-2.0

//! **A document named in the global Launcher**, made while the Launcher waits.
//!
//! One request carries the document whole under an id chosen here, so asking
//! again after a lost answer cannot make a second one. A Store that is still
//! starting is waited for.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use koru_store_core::ids::{DocumentId, WorkspaceId};
use koru_workspace::pasted::is_final;
use koru_workspace::store::ClientFactory;

const RETRY_FIRST: Duration = Duration::from_millis(100);
const RETRY_MOST: Duration = Duration::from_secs(2);

/// A save under way. Dropping it changes nothing: it goes on to its end.
pub struct DocumentSave {
    pub document: DocumentId,
    stop: Arc<AtomicBool>,
}

impl DocumentSave {
    /// Make it on a thread of its own. `done` hears once whether the Store has
    /// it, unless it was [stopped](Self::stop) before.
    pub fn start(
        connect: ClientFactory,
        workspace: WorkspaceId,
        title: String,
        done: impl FnOnce(DocumentId, bool) + Send + 'static,
    ) -> std::io::Result<Self> {
        let document = DocumentId::new();
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        std::thread::Builder::new()
            .name("koru-agent document".into())
            .spawn(move || {
                let mut pause = RETRY_FIRST;
                while !stopped.load(Ordering::Relaxed) {
                    let made = connect().and_then(|client| {
                        koru_workspace::create_document_with_id(
                            &client, workspace, document, &title,
                        )
                    });
                    match made {
                        Ok(_) => return done(document, true),
                        Err(error) if is_final(error.code) => {
                            tracing::warn!(code = ?error.code, "a document could not be created");
                            return done(document, false);
                        }
                        Err(_) => {}
                    }
                    std::thread::sleep(pause);
                    pause = (pause * 2).min(RETRY_MOST);
                }
            })?;
        Ok(Self { document, stop })
    }

    /// Send nothing that was not sent yet. The request may be on its way, so
    /// the document may exist all the same.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}
