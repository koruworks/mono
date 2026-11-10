// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_account_runtime::identity::SqliteTrustRepository;
use koru_device::{
    DeviceDescriptorV1, DeviceId, DeviceSigningKey, ReplicationEndpointSecret, TrustRepository,
};
use koru_store_core::{
    ProfileId,
    creation::{Intent, Retry, WorkspaceFields},
};
use std::sync::atomic::AtomicUsize;

async fn within<T>(work: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(std::time::Duration::from_secs(10), work)
        .await
        .expect("creation fixture deadline")
}
struct Release(std::sync::mpsc::Sender<()>);
impl Release {
    fn send(&self, value: ()) -> std::result::Result<(), std::sync::mpsc::SendError<()>> {
        self.0.send(value)
    }
}
impl Drop for Release {
    fn drop(&mut self) {
        let _ = self.0.send(());
    }
}

struct Gate {
    entered: oneshot::Sender<()>,
    release: std::sync::mpsc::Receiver<()>,
}
struct Journal {
    repository: Mutex<SqliteTrustRepository>,
    key: DeviceSigningKey,
    calls: AtomicUsize,
    contexts: AtomicUsize,
    pause: Mutex<Option<Gate>>,
}
impl Journal {
    fn new() -> Arc<Self> {
        let key = DeviceSigningKey::from_secret_bytes([17; 32]);
        let endpoint = ReplicationEndpointSecret::from_secret_bytes([18; 32]);
        let mut repository = SqliteTrustRepository::in_memory().unwrap();
        repository
            .initialize(&DeviceDescriptorV1::new(
                DeviceId::new(),
                "Fixture".into(),
                &key,
                endpoint.endpoint_id(),
                1,
            ))
            .unwrap();
        Arc::new(Self {
            repository: Mutex::new(repository),
            key,
            calls: AtomicUsize::new(0),
            contexts: AtomicUsize::new(0),
            pause: Mutex::new(None),
        })
    }
}
impl Issuer for Journal {
    fn context(&self) -> Result<DeviceIdentity> {
        self.contexts.fetch_add(1, Ordering::SeqCst);
        Ok(self.repository.lock().unwrap().creation_issuer().unwrap())
    }
    fn issue(&self, request: &Request) -> Result<Seal> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let gate = self.pause.lock().unwrap().take();
        if let Some(gate) = gate {
            let _ = gate.entered.send(());
            let _ = gate.release.recv();
        }
        self.repository
            .lock()
            .unwrap()
            .issue_workspace_creation(request, &self.key, 123)
            .map_err(|error| {
                Error::bare(if error.code == "creation_conflict" {
                    Code::IdempotencyConflict
                } else {
                    Code::CreationUnavailable
                })
            })
    }
}
fn request(journal: &Journal) -> Request {
    Request {
        retry: Retry {
            operation: uuid::Uuid::new_v4(),
            issuer: journal.context().unwrap(),
        },
        intent: Intent {
            profile: ProfileId::new(),
            welcome: None,
            workspace: WorkspaceFields {
                name: "Fixture".into(),
                icon: None,
                color: None,
            },
        },
    }
}
fn pair(journal: Arc<Journal>) -> (Link, Link) {
    pair_with_handle(Arc::new(IssuerHandle::new(journal)))
}
fn pair_with_handle(issuer: Arc<IssuerHandle>) -> (Link, Link) {
    let (a, b) = tokio::io::duplex(1024);
    (
        Link::attach_with_creation(a, Side::Agent, None, Some(issuer)).unwrap(),
        Link::attach(b, Side::Gateway, None).unwrap(),
    )
}

#[tokio::test]
async fn replacements_cannot_queue_orphaned_blocking_journal_work() {
    within(async {
        let journal = Journal::new();
        let issuer = Arc::new(IssuerHandle::new(journal.clone()));
        let request = request(&journal);
        let (entered, waiting) = oneshot::channel();
        let (release, blocked) = std::sync::mpsc::channel();
        let release = Release(release);
        *journal.pause.lock().unwrap() = Some(Gate {
            entered,
            release: blocked,
        });
        let (agent, gateway) = pair_with_handle(issuer.clone());
        let call = {
            let request = request.clone();
            tokio::spawn(async move { gateway.issue_creation(request).await })
        };
        waiting.await.unwrap();
        agent.close();
        assert!(call.await.unwrap().is_err());
        let contexts = journal.contexts.load(Ordering::SeqCst);
        for _ in 0..CAPACITY + 1 {
            let (replacement, client) = pair_with_handle(issuer.clone());
            assert_eq!(
                client
                    .issue_creation(request.clone())
                    .await
                    .unwrap_err()
                    .code(),
                Code::CreationUnavailable
            );
            assert_eq!(
                client.creation_context().await.unwrap_err().code(),
                Code::CreationUnavailable
            );
            replacement.close();
        }
        // Only the original actual journal call has entered; no replacement work
        // was spawned to wait on its repository. Its permit outlives link close.
        assert_eq!(journal.calls.load(Ordering::SeqCst), 1);
        assert_eq!(journal.contexts.load(Ordering::SeqCst), contexts);
        assert_eq!(issuer.available.available_permits(), 0);
        release.send(()).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while issuer.available.available_permits() == 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let (_agent, client) = pair_with_handle(issuer);
        let seal = client.issue_creation(request.clone()).await.unwrap();
        assert_eq!(journal.issue(&request).unwrap(), seal);
    })
    .await;
}

#[tokio::test]
async fn delayed_old_reply_cannot_publish_but_committed_journal_retry_uses_new_attempt() {
    within(async {
        let journal = Journal::new();
        let issuer = Arc::new(IssuerHandle::new(journal.clone()));
        let request = request(&journal);
        let (entered, waiting) = oneshot::channel();
        let (release, blocked) = std::sync::mpsc::channel();
        let release = Release(release);
        *journal.pause.lock().unwrap() = Some(Gate {
            entered,
            release: blocked,
        });
        let (agent, gateway) = pair_with_handle(issuer.clone());
        let old = gateway.creation_attempt();
        let call = {
            let gateway = gateway.clone();
            let request = request.clone();
            tokio::spawn(async move { gateway.issue_creation(request).await })
        };
        waiting.await.unwrap();
        agent.close();
        release.send(()).unwrap();
        assert!(call.await.unwrap().is_err());
        assert!(old.with_current(|| Ok(())).is_err());
        while issuer.available.available_permits() == 0 {
            tokio::task::yield_now().await;
        }
        let (_agent, replacement) = pair_with_handle(issuer);
        let seal = replacement.issue_creation(request.clone()).await.unwrap();
        assert_eq!(journal.issue(&request).unwrap(), seal);
        assert!(old.with_current(|| Ok(())).is_err());
    })
    .await;
}

#[tokio::test]
async fn cancelled_caller_reply_releases_its_bounded_slot_without_closing_other_calls() {
    within(async {
        let journal = Journal::new();
        let request = request(&journal);
        let (entered, waiting) = oneshot::channel();
        let (release, blocked) = std::sync::mpsc::channel();
        let release = Release(release);
        *journal.pause.lock().unwrap() = Some(Gate {
            entered,
            release: blocked,
        });
        let (_agent, gateway) = pair(journal);
        let call = {
            let gateway = gateway.clone();
            tokio::spawn(async move { gateway.issue_creation(request).await })
        };
        waiting.await.unwrap();
        call.abort();
        assert!(call.await.unwrap_err().is_cancelled());
        assert_eq!(gateway.core.creation.waiting.lock().unwrap().calls.len(), 1);
        release.send(()).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while !gateway
                .core
                .creation
                .waiting
                .lock()
                .unwrap()
                .calls
                .is_empty()
            {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert!(gateway.creation_context().await.is_ok());
    })
    .await;
}

#[tokio::test]
async fn actual_codec_queue_and_journal_preserve_retry_and_current_incarnation() {
    within(async {
        let journal = Journal::new();
        let request = request(&journal);
        let (agent, gateway) = pair(journal.clone());
        assert_eq!(
            gateway.creation_context().await.unwrap(),
            request.retry.issuer
        );
        let seal = gateway.issue_creation(request.clone()).await.unwrap();
        assert_eq!(gateway.issue_creation(request.clone()).await.unwrap(), seal);
        let mut changed = request.clone();
        changed.intent.workspace.name = "Changed".into();
        assert_eq!(
            gateway.issue_creation(changed).await.unwrap_err().code(),
            Code::IdempotencyConflict
        );
        let mut wrong = request.clone();
        wrong.retry.issuer.endpoint[0] ^= 1;
        assert_eq!(
            gateway.issue_creation(wrong).await.unwrap_err().code(),
            Code::CreationUnavailable
        );
        let old_attempt = gateway.creation_attempt();
        agent.close();
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while !gateway.is_closed() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert!(old_attempt.with_current(|| Ok(())).is_err());
        let (_agent, new_gateway) = pair(journal);
        assert_eq!(new_gateway.issue_creation(request).await.unwrap(), seal);
        assert!(old_attempt.with_current(|| Ok(())).is_err());
    })
    .await;
}

#[tokio::test]
async fn complete_encoded_bounds_refuse_before_issuer_without_closing_bridge() {
    within(async {
        let journal = Journal::new();
        let (_agent, gateway) = pair(journal.clone());
        let mut value = request(&journal);
        value.intent.workspace.color = Some(String::new());
        let overhead = encode(&RequestBody::Issue(value.clone())).unwrap().len();
        value.intent.workspace.color = Some("x".repeat(MAX_CONTROL - overhead));
        assert_eq!(
            encode(&RequestBody::Issue(value.clone())).unwrap().len(),
            MAX_CONTROL
        );
        assert!(
            value.intent.canonical().unwrap().len() < koru_store_core::creation::MAX_REQUEST_BYTES
        );
        gateway.issue_creation(value.clone()).await.unwrap();
        assert_eq!(journal.calls.load(Ordering::SeqCst), 1);
        value.intent.workspace.color.as_mut().unwrap().push('x');
        assert_eq!(
            gateway
                .issue_creation(value.clone())
                .await
                .unwrap_err()
                .code(),
            Code::PayloadTooLarge
        );
        value.intent.workspace.color = Some("\n".repeat(33_000));
        assert!(value.intent.canonical().is_ok());
        assert_eq!(
            gateway
                .issue_creation(value.clone())
                .await
                .unwrap_err()
                .code(),
            Code::PayloadTooLarge
        );
        value.intent.workspace.color =
            Some("x".repeat(koru_store_core::creation::MAX_REQUEST_BYTES + 1));
        assert_eq!(
            gateway.issue_creation(value).await.unwrap_err().code(),
            Code::PayloadTooLarge
        );
        assert_eq!(journal.calls.load(Ordering::SeqCst), 1);
        assert!(gateway.creation_context().await.is_ok());
    })
    .await;
}

#[tokio::test]
async fn paused_issuer_does_not_block_frames_and_close_drains_bounded_pending_calls() {
    within(async {
        let journal = Journal::new();
        let (entered, waiting) = oneshot::channel();
        let (release, blocked) = std::sync::mpsc::channel();
        let release = Release(release);
        *journal.pause.lock().unwrap() = Some(Gate {
            entered,
            release: blocked,
        });
        let (agent, gateway) = pair(journal.clone());
        let call = {
            let gateway = gateway.clone();
            let request = request(&journal);
            tokio::spawn(async move { gateway.issue_creation(request).await })
        };
        waiting.await.unwrap();
        agent
            .core
            .control
            .try_send(WireFrame {
                kind: Kind::Disconnected,
                session_id: 42,
                body: vec![],
            })
            .unwrap();
        assert!(matches!(
            tokio::time::timeout(
                std::time::Duration::from_secs(2),
                gateway.connection_event()
            )
            .await
            .unwrap(),
            Some(ConnectionEvent::Disconnected { connection_id: 42 })
        ));
        let mut calls = Vec::new();
        for _ in 1..CAPACITY {
            let gateway = gateway.clone();
            calls.push(tokio::spawn(
                async move { gateway.creation_context().await },
            ));
        }
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while gateway.core.creation.waiting.lock().unwrap().calls.len() < CAPACITY {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(
            gateway.creation_context().await.unwrap_err().code(),
            Code::CreationUnavailable
        );
        gateway.close();
        release.send(()).unwrap();
        assert!(call.await.unwrap().is_err());
        for call in calls {
            assert!(call.await.unwrap().is_err());
        }
        assert!(
            gateway
                .core
                .creation
                .waiting
                .lock()
                .unwrap()
                .calls
                .is_empty()
        );
    })
    .await;
}

#[tokio::test]
async fn wrong_direction_unknown_and_duplicate_correlations_are_not_authority() {
    within(async {
        let journal = Journal::new();
        let (agent, gateway) = pair(journal.clone());
        let frame = || WireFrame {
            kind: Kind::CreationReply,
            session_id: 999,
            body: encode(&Reply::Context(journal.context().unwrap())).unwrap(),
        };
        assert!(dispatch(&agent.core, frame()).is_err());
        assert!(dispatch(&gateway.core, frame()).is_err());
        let (sender, receiver) = oneshot::channel();
        gateway
            .core
            .creation
            .waiting
            .lock()
            .unwrap()
            .calls
            .insert(999, sender);
        dispatch(&gateway.core, frame()).unwrap();
        assert!(matches!(receiver.await.unwrap(), Reply::Context(_)));
        assert!(dispatch(&gateway.core, frame()).is_err());
    })
    .await;
}
