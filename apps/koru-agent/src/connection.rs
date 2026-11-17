// SPDX-License-Identifier: MPL-2.0

//! One shell's socket: a reader thread, and a writer with a queue.
//!
//! ## The event loop performs no blocking IPC, in either direction
//!
//! This is the load-bearing rule of the whole agent, and the reason a
//! connection is two threads rather than a socket the loop reads when it feels
//! like it.
//!
//! **A named pipe blocks when the peer stops reading.** So a shell that hangs —
//! or is being debugged, or is paging back in after the machine slept — would
//! otherwise freeze the tray, the hotkey, the overlay and every *other* shell's
//! routing, from inside a `write_all` the loop is sitting in. The failure is
//! total and it looks like the agent has crashed.
//!
//! So:
//!
//! - the **reader** parks on `read_exact` forever and raises what arrives. No
//!   timeout: an idle shell is idle on purpose, and a deadline there would turn
//!   quiet into a disconnection;
//! - the **writer** owns a queue. The loop calls [`Connection::send`], which
//!   pushes and returns. Nothing it does can wait on a peer.
//!
//! `interprocess`'s `Stream::split` gives a `RecvHalf` and a `SendHalf` that are
//! both `Send`, which is what makes this possible at all.
//!
//! ## EOF is the only disconnect signal
//!
//! No heartbeat and no liveness poll. The reader thread ending — clean close,
//! crash, or kill — raises [`AgentEvent::ShellGone`], which is the same argument
//! the rendezvous makes about liveness: you cannot read from a socket nobody is
//! holding. A failed *write* raises it too, because a socket that will not take
//! a byte is one nobody is holding either, and the routing decision has to be
//! made again rather than the result being lost into it.

use std::io::Write;
use std::sync::mpsc::{Receiver, Sender, channel};

use koru_agent_wire::{FRAME_VERSION, FromAgent, FromShell};
use koru_ipc::Stream;

use crate::event::{AgentEvent, Waker};
use crate::registry::ConnectionId;

/// A live shell connection, from the loop's side.
///
/// Holding one is what keeps the writer thread alive; dropping it closes the
/// queue, the writer ends, and the socket goes with it.
pub struct Connection {
    id: ConnectionId,
    outbound: Sender<FromAgent>,
}

impl Connection {
    pub fn id(&self) -> ConnectionId {
        self.id
    }

    /// Queue a message. **Returns immediately, always.**
    ///
    /// `false` means the writer has gone, which is a disconnection the loop
    /// should treat exactly as an EOF — see the module note on why a failed
    /// write is not a lost message but a stale entry.
    pub fn send(&self, message: FromAgent) -> bool {
        self.outbound.send(message).is_ok()
    }

    /// A handle a worker can answer through.
    ///
    /// The loop cannot wait for a slow job — ensuring the store takes seconds —
    /// so the job is given the queue directly and replies when it is done. The
    /// connection may be gone by then, and a send into a closed queue is simply
    /// dropped: the shell that asked has stopped listening.
    pub fn sender(&self) -> Sender<FromAgent> {
        self.outbound.clone()
    }
}

/// A connection over an in-memory channel, for asserting what the loop queues.
/// `adopt` needs a real socket; a test needs to read the frames back.
#[cfg(test)]
impl Connection {
    pub fn for_test(id: ConnectionId) -> (Self, Receiver<FromAgent>) {
        let (outbound, queue) = channel();
        (Connection { id, outbound }, queue)
    }
}

/// Take over an accepted socket: split it and start the writer. The reader
/// is handed back unstarted ([`Unread`]); the caller starts it once the loop
/// has been told the shell arrived.
///
/// The handshake has already happened on the caller's thread — see
/// [`crate::rendezvous`] — because a peer that will not be talked to should
/// never have had two threads spawned for it.
pub fn adopt(
    id: ConnectionId,
    stream: Stream,
    waker: Waker,
) -> std::io::Result<(Connection, Unread)> {
    // `Stream::split` hands back halves that are both `Send`, which is what
    // makes a reader thread and a writer thread over one socket possible.
    let (recv, send) = koru_ipc::split(stream);
    let (outbound, queue) = channel::<FromAgent>();

    std::thread::Builder::new()
        .name(format!("koru-agent shell {} writer", id.0))
        .spawn(move || write_until_closed(send, queue))?;

    Ok((
        Connection { id, outbound },
        Unread {
            id,
            recv: Box::new(recv),
            waker,
        },
    ))
}

/// The reading half of an adopted connection, **not read yet**.
///
/// Nothing a shell says may reach the loop before the loop has been told the
/// shell arrived: `ShellArrived` carries the pid the operating system gave
/// for the socket, and a request handled before it — a first-party grant, a
/// `Hello` matched against the pid — finds no pid and is refused or
/// mismatched. The reader used to start inside [`adopt`], before the accept
/// thread raised `ShellArrived`, and a window that asked for its grant at
/// once lost that race about one time in ten (the 2026-11-16 smoke run:
/// `first-party grant … pid=None refused=Some(Unverified)` logged before
/// `transport arrived … pid=Some(…)`). So the accept thread starts it, after
/// raising `ShellArrived` ([`crate::rendezvous`]).
pub struct Unread {
    id: ConnectionId,
    recv: Box<dyn std::io::Read + Send>,
    waker: Waker,
}

impl Unread {
    /// Start reading: every frame from here on is raised as `ShellSaid`, and
    /// the end of the socket as `ShellGone`. Call it only once `ShellArrived`
    /// for this connection has been raised.
    pub fn start(self) -> std::io::Result<()> {
        let Self { id, recv, waker } = self;
        std::thread::Builder::new()
            .name(format!("koru-agent shell {} reader", id.0))
            .spawn(move || read_until_eof(id, recv, waker))?;
        Ok(())
    }
}

/// Read frames until the socket ends, raising each one.
///
/// **The version is checked on every frame, not only the first.** A peer that
/// changed its framing mid-stream is not something that happens by accident,
/// and reading its bodies anyway would be parsing a format we have just
/// established we do not know.
fn read_until_eof(id: ConnectionId, recv: impl std::io::Read, waker: Waker) {
    let mut recv = recv;
    loop {
        let (version, body) = match koru_ipc::frame::read_raw(&mut recv) {
            Ok(frame) => frame,
            // Every ending arrives here: a clean close, a crash, a kill, and a
            // frame that was not ours. They are the same to the registry.
            Err(_) => break,
        };
        if crate::handshake::framing(version) != crate::handshake::Framing::Understood {
            break;
        }
        let Ok(message) = koru_ipc::frame::decode::<FromShell>(&body) else {
            // A body this agent cannot read, in a framing it can. Not fatal to
            // the connection: the next frame may be fine, and dropping a shell
            // over one malformed message would be a worse outcome than ignoring
            // it.
            koru_ipc::ipc_debug!("shell {}: a message that would not decode", id.0);
            continue;
        };
        let FromShell::Request { id: request, body } = message;
        waker.wake(AgentEvent::ShellSaid {
            connection: id,
            id: request,
            body: Box::new(body),
            read_at: std::time::Instant::now(),
        });
    }
    waker.wake(AgentEvent::ShellGone { connection: id });
}

/// Write queued messages until the queue closes or the socket refuses.
///
/// Ending quietly on a write failure is deliberate: the *reader* is what
/// reports the disconnection, and both threads raising `ShellGone` would make
/// the registry's removal happen twice — which is harmless, because `gone` is
/// idempotent, but the log would show two disconnections where there was one.
fn write_until_closed(send: impl Write, queue: Receiver<FromAgent>) {
    let mut send = send;
    while let Ok(message) = queue.recv() {
        if koru_ipc::frame::write_frame(&mut send, FRAME_VERSION, &message).is_err() {
            break;
        }
    }
}
