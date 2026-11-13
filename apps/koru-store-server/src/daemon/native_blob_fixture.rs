// SPDX-License-Identifier: MPL-2.0

//! Explicit isolated native fixture only. Never infer a medium from an app
//! channel/default root; callers supply the exact temporary Store backend root.
use super::*;

pub(crate) struct Worker {
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

pub(crate) fn install(state: Arc<AppState>, store_root: &Path) -> Worker {
    assert!(store_root.is_absolute());
    assert!(
        state.set_shared_blob_objects(Arc::new(shared_blobs::SqliteObjects::new(
            SqliteBackend::new(store_root).objects(),
        )))
    );
    let (requests, receiver) = tokio::sync::mpsc::channel(16);
    assert!(state.set_scoped_blob_service(Arc::new(StoreWorkerClient { requests })));
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let thread = std::thread::Builder::new()
        .name("native-scoped-blob-fixture".into())
        .spawn(move || {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .unwrap()
                .block_on(async move {
                    tokio::select! {
                        _ = dispatch::serve(receiver,state) => {},
                        _ = stopped => {},
                    }
                });
        })
        .unwrap();
    Worker {
        stop: Some(stop),
        thread: Some(thread),
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(thread) = self.thread.take() {
            thread.join().expect("owned native blob worker");
        }
    }
}
