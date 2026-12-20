// SPDX-License-Identifier: MPL-2.0

//! Who is on the other end.
//!
//! The only thing in this crate that is about a *peer* rather than about bytes,
//! and it is here because both answers come off the transport rather than out
//! of anything the peer said.
//!
//! ## A pid a peer told you is not a pid
//!
//! It is a claim. A process that hands one over can hand over somebody else's,
//! and a well-behaved process that restarts hands over one that has been reused
//! — so a routing table keyed on a self-reported pid eventually addresses the
//! wrong window, and a `AllowSetForegroundWindow` on one gives away a
//! capability nobody chose. [`peer_pid`] asks the operating system instead.
//!
//! ## Who answers, per platform
//!
//! - **Windows**: `GetNamedPipeClientProcessId`, through `interprocess`'s
//!   `peer_creds`.
//! - **Linux** (and Android): `SO_PEERCRED`, through the same call. The pid is
//!   the one that called `connect`.
//! - **macOS**: `LOCAL_PEERPID`, asked here directly. `interprocess` reads
//!   `LOCAL_PEERCRED` on Darwin, which fills an `xucred` — a uid and groups,
//!   **no pid** — so its `pid()` is `None` there, and a Mac that relied on
//!   it refused every first-party grant. Darwin's answer is *the process that
//!   last used the peer's end of the socket*, not the one that connected:
//!   found by experiment, a forked child writing to an inherited socket
//!   becomes the answer. Read when the connection is accepted, as every
//!   caller here does, it is the connector.
//! - **Everything else**, iOS included: `None`. iOS shares Darwin's `xucred`
//!   and has the same socket option, but nothing there asks for a pid, and an
//!   answer nobody has run is not one to hand out.
//!
//! Where there is no answer the caller must degrade rather than guess, and a
//! caller deciding something on the pid must refuse. **The connection is the
//! identity; the pid is only a capability**, so "the window did not come
//! forward" is the worst that a missing one can cost a caller that only wanted
//! to foreground somebody.

use interprocess::local_socket::traits::StreamCommon;

/// The process at the other end of `stream`, if the platform will say.
///
/// Takes the blocking [`Stream`](crate::Stream) rather than any
/// `StreamCommon`: macOS needs the socket itself, and that is reachable from
/// the concrete type and not through the trait. Every caller reads the pid off
/// a freshly accepted or freshly connected blocking stream.
///
/// `u32` on both platforms: a Unix `pid_t` is signed and a Windows process id
/// is not, but a live pid is never negative and every Win32 call that takes one
/// takes a `u32`.
pub fn peer_pid(stream: &crate::Stream) -> Option<u32> {
    #[cfg(target_os = "macos")]
    {
        darwin::peer_pid(stream)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let pid = stream.peer_creds().ok().and_then(|creds| creds.pid())?;
        #[cfg(windows)]
        {
            Some(pid)
        }
        #[cfg(unix)]
        {
            u32::try_from(pid).ok()
        }
    }
}

#[cfg(target_os = "macos")]
mod darwin {
    use std::os::fd::AsRawFd;

    /// `LOCAL_PEERPID` on the connected socket. Any failure is `None`: a peer
    /// that has already gone answers `ENOTCONN`, and a pid that is not a live
    /// process id (zero or negative) is not one to act on.
    pub(super) fn peer_pid(stream: &crate::Stream) -> Option<u32> {
        let crate::Stream::UdSocket(socket) = stream;
        let mut pid: libc::pid_t = 0;
        let mut length = libc::socklen_t::try_from(size_of::<libc::pid_t>()).ok()?;
        // SAFETY: `pid` is writable for exactly `length` bytes, and the
        // descriptor is borrowed from a stream that outlives the call.
        let status = unsafe {
            libc::getsockopt(
                socket.inner().as_raw_fd(),
                libc::SOL_LOCAL,
                libc::LOCAL_PEERPID,
                (&raw mut pid).cast(),
                &raw mut length,
            )
        };
        if status != 0 || usize::try_from(length).ok()? != size_of::<libc::pid_t>() || pid <= 0 {
            return None;
        }
        u32::try_from(pid).ok()
    }
}

/// Whether the peer is the same OS user as this process.
///
/// **Defence in depth, not the guarantee.** The guarantee is the security
/// descriptor on Windows and the directory mode on Unix, both of which stop the
/// connection before it exists. This catches the case where one of those was
/// wrong — an inherited directory, a descriptor that failed to apply — and it
/// is cheap enough to be worth having for that alone.
///
/// Unavailable credentials are **not** evidence of an intruder: refusing every
/// client on a platform that does not report them would make the service
/// unusable there, and the endpoint's own permissions still hold. On Windows
/// this is always `true` — the API reports the peer's pid but not its SID, and
/// a pid is subject to reuse, so there is nothing here that the descriptor
/// applied at creation does not already do better.
pub fn same_user<S: StreamCommon>(stream: &S) -> bool {
    #[cfg(unix)]
    {
        match stream.peer_creds() {
            Ok(creds) => creds.euid() == Some(crate::endpoint::owner::current_uid()),
            Err(_) => true,
        }
    }
    #[cfg(windows)]
    {
        let _ = stream;
        true
    }
}
