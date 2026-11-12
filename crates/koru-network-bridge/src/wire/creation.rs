// SPDX-License-Identifier: MPL-2.0

//! Creation RPC is local to one authenticated supervised bridge. It is never
//! routed as a device session. SQL/signing runs on a bounded background queue.
use super::*;
use koru_store_core::{
    Code, Error, Result,
    creation::{Request, Seal},
    profile_units::binding::DeviceIdentity,
};

pub const CAPACITY: usize = 32;

/// Agent-owned, synchronous work. The bridge calls it only on a blocking task,
/// never its frame reader. Implementations use the existing identity journal.
pub trait Issuer: Send + Sync {
    fn context(&self) -> Result<DeviceIdentity>;
    fn issue(&self, request: &Request) -> Result<Seal>;
}

/// Construct once for the Agent's loaded identity, then share across every
/// supervised connection. A disconnected attempt cannot enqueue another
/// blocking journal operation while its previous operation is still running.
pub struct IssuerHandle {
    issuer: Arc<dyn Issuer>,
    available: Arc<tokio::sync::Semaphore>,
}
impl IssuerHandle {
    pub fn new(issuer: Arc<dyn Issuer>) -> Self {
        Self {
            issuer,
            available: Arc::new(tokio::sync::Semaphore::new(1)),
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) enum RequestBody {
    Context,
    Issue(Request),
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
enum Reply {
    Context(DeviceIdentity),
    Issued(Seal),
    Refused(Refusal),
}

/// Closed public tokens only: provider error strings may contain private data.
#[derive(Serialize, Deserialize)]
enum Refusal {
    Unavailable,
    TooLarge,
    Conflict,
    Invalid,
}
impl Refusal {
    fn from_error(error: &Error) -> Self {
        match error.code() {
            Code::PayloadTooLarge => Self::TooLarge,
            Code::IdempotencyConflict => Self::Conflict,
            Code::InvalidRequest => Self::Invalid,
            _ => Self::Unavailable,
        }
    }
    fn error(self) -> Error {
        Error::bare(match self {
            Self::Unavailable => Code::CreationUnavailable,
            Self::TooLarge => Code::PayloadTooLarge,
            Self::Conflict => Code::IdempotencyConflict,
            Self::Invalid => Code::InvalidRequest,
        })
    }
}

struct Waiting {
    next: u64,
    // A cancelled caller retains its bounded slot until its reply or close.
    // Dropping the receiver must not turn its legitimate late reply into a
    // protocol error, nor permit an unbounded queue of abandoned SQL requests.
    calls: HashMap<u64, oneshot::Sender<Reply>>,
}

pub(super) struct State {
    waiting: Mutex<Waiting>,
    last_incoming: Mutex<u64>,
    requests: mpsc::Sender<(u64, RequestBody)>,
}
impl State {
    pub(super) fn new() -> (Self, mpsc::Receiver<(u64, RequestBody)>) {
        let (requests, receiver) = mpsc::channel(CAPACITY);
        (
            Self {
                waiting: Mutex::new(Waiting {
                    next: 1,
                    calls: HashMap::new(),
                }),
                last_incoming: Mutex::new(0),
                requests,
            },
            receiver,
        )
    }
    /// Creation calls waiting for a reply, for the signer family's
    /// independence test.
    #[cfg(test)]
    pub(super) fn in_flight(&self) -> usize {
        self.waiting
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .calls
            .len()
    }
    pub(super) fn close(&self) {
        self.waiting
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .calls
            .clear();
    }
}

impl Link {
    pub fn creation_attempt(&self) -> Attempt {
        Attempt {
            core: Arc::downgrade(&self.core),
        }
    }
    pub async fn creation_context(&self) -> Result<DeviceIdentity> {
        match self.creation_call(RequestBody::Context).await? {
            Reply::Context(identity) => self.with_creation_current(|| Ok(identity)),
            Reply::Refused(reason) => Err(reason.error()),
            _ => Err(unavailable()),
        }
    }

    pub async fn issue_creation(&self, request: Request) -> Result<Seal> {
        request.intent.canonical()?;
        match self
            .creation_call(RequestBody::Issue(request.clone()))
            .await?
        {
            Reply::Issued(seal) => {
                seal.check_request(&request)?;
                self.with_creation_current(|| Ok(seal))
            }
            Reply::Refused(reason) => Err(reason.error()),
            _ => Err(unavailable()),
        }
    }

    /// Holds only the current local attempt guard. Callers must not do async
    /// work, signing or workspace preparation inside this synchronous callback.
    pub fn with_creation_current<T>(&self, effect: impl FnOnce() -> Result<T>) -> Result<T> {
        self.creation_attempt().with_current(effect)
    }

    async fn creation_call(&self, request: RequestBody) -> Result<Reply> {
        let body = encode(&request)?;
        let receiver = self.with_creation_current(|| {
            let mut pending = self
                .core
                .creation
                .waiting
                .lock()
                .map_err(|_| unavailable())?;
            if pending.calls.len() >= CAPACITY {
                return Err(unavailable());
            }
            let id = pending.next;
            pending.next = id.checked_add(1).ok_or_else(unavailable)?;
            let (sender, receiver) = oneshot::channel();
            pending.calls.insert(id, sender);
            // ID allocation and enqueue share one short lock, so IDs arrive
            // monotonically even when callers issue concurrently.
            if self
                .core
                .control
                .try_send(WireFrame {
                    kind: Kind::CreationRequest,
                    session_id: id,
                    body,
                })
                .is_err()
            {
                pending.calls.remove(&id);
                return Err(unavailable());
            }
            Ok(receiver)
        })?;
        receiver.await.map_err(|_| unavailable())
    }
}

/// A permit may observe this attempt, but cannot keep its transport alive.
#[derive(Clone)]
pub struct Attempt {
    core: std::sync::Weak<Core>,
}
impl Attempt {
    pub fn with_current<T>(&self, effect: impl FnOnce() -> Result<T>) -> Result<T> {
        let core = self.core.upgrade().ok_or_else(unavailable)?;
        let _guard = core.current.read().map_err(|_| unavailable())?;
        if core.side != Side::Gateway
            || core.closed.load(Ordering::Acquire)
            || core.writer.is_closed()
            || core.control.is_closed()
        {
            return Err(unavailable());
        }
        effect()
    }
}

pub(super) fn start(
    core: &Arc<Core>,
    mut requests: mpsc::Receiver<(u64, RequestBody)>,
    issuer: Option<Arc<IssuerHandle>>,
) {
    let weak = Arc::downgrade(core);
    let task = core.runtime.spawn(async move {
        while let Some((id, request)) = requests.recv().await {
            let Some(core) = weak.upgrade() else {
                break;
            };
            if core.closed.load(Ordering::Acquire) {
                break;
            }
            let work = issuer.as_ref().and_then(|issuer| {
                issuer
                    .available
                    .clone()
                    .try_acquire_owned()
                    .ok()
                    .map(|permit| (issuer.issuer.clone(), permit))
            });
            // The blocking closure owns the cross-attempt permit even if close
            // aborts this awaiting task. SQL already running is not cancelled;
            // its durable result remains replayable. Context also refuses while
            // a retired attempt is finishing, rather than queuing more work.
            let reply = if let Some((issuer, permit)) = work {
                tokio::task::spawn_blocking(move || {
                    let _permit = permit;
                    execute(Some(issuer.as_ref()), request)
                })
                .await
                .unwrap_or(Reply::Refused(Refusal::Unavailable))
            } else {
                Reply::Refused(Refusal::Unavailable)
            };
            if core.closed.load(Ordering::Acquire) {
                break;
            }
            if send_reply(&core, id, reply).is_err() {
                close(&core);
                break;
            }
        }
    });
    register_task(core, task.abort_handle());
}

fn execute(issuer: Option<&dyn Issuer>, request: RequestBody) -> Reply {
    let Some(issuer) = issuer else {
        return Reply::Refused(Refusal::Unavailable);
    };
    let result = match request {
        RequestBody::Context => issuer.context().map(Reply::Context),
        RequestBody::Issue(request) => request
            .intent
            .canonical()
            .and_then(|_| issuer.issue(&request))
            .and_then(|seal| {
                seal.check_request(&request)?;
                Ok(Reply::Issued(seal))
            }),
    };
    result.unwrap_or_else(|error| Reply::Refused(Refusal::from_error(&error)))
}

pub(super) fn dispatch(
    core: &Arc<Core>,
    frame: WireFrame,
) -> std::result::Result<(), &'static str> {
    if core.closed.load(Ordering::Acquire) {
        return Err("creation bridge closed");
    }
    match (core.side, frame.kind) {
        (Side::Agent, Kind::CreationRequest) => {
            let request: RequestBody =
                serde_json::from_slice(&frame.body).map_err(|_| "invalid creation request")?;
            let mut last = core
                .creation
                .last_incoming
                .lock()
                .map_err(|_| "creation lock failed")?;
            if frame.session_id == 0 || frame.session_id <= *last {
                return Err("repeated creation request");
            }
            *last = frame.session_id;
            drop(last);
            if let RequestBody::Issue(request) = &request {
                if let Err(error) = request.intent.canonical() {
                    return send_reply(
                        core,
                        frame.session_id,
                        Reply::Refused(Refusal::from_error(&error)),
                    );
                }
            }
            if core
                .creation
                .requests
                .try_send((frame.session_id, request))
                .is_err()
            {
                send_reply(core, frame.session_id, Reply::Refused(Refusal::Unavailable))?;
            }
        }
        (Side::Gateway, Kind::CreationReply) => {
            let reply =
                serde_json::from_slice(&frame.body).map_err(|_| "invalid creation reply")?;
            let sender = core
                .creation
                .waiting
                .lock()
                .map_err(|_| "creation lock failed")?
                .calls
                .remove(&frame.session_id)
                .ok_or("unknown creation reply")?;
            let _ = sender.send(reply);
        }
        _ => return Err("wrong creation frame direction"),
    }
    Ok(())
}

fn send_reply(core: &Arc<Core>, id: u64, reply: Reply) -> std::result::Result<(), &'static str> {
    let body = encode(&reply).map_err(|_| "creation reply exceeds bound")?;
    core.control
        .try_send(WireFrame {
            kind: Kind::CreationReply,
            session_id: id,
            body,
        })
        .map_err(|_| "creation reply queue unavailable")
}

fn encode(value: &impl Serialize) -> Result<Vec<u8>> {
    struct Bounded(Vec<u8>);
    impl Write for Bounded {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if self.0.len().saturating_add(bytes.len()) > MAX_CONTROL {
                return Err(std::io::Error::other("creation frame exceeds bound"));
            }
            self.0.extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut writer = Bounded(Vec::new());
    serde_json::to_writer(&mut writer, value).map_err(|_| Error::bare(Code::PayloadTooLarge))?;
    Ok(writer.0)
}

fn unavailable() -> Error {
    Error::bare(Code::CreationUnavailable)
}

#[cfg(test)]
mod tests;
