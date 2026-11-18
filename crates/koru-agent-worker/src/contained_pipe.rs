// SPDX-License-Identifier: MPL-2.0

//! One bounded exchange with a shipped child. Inherited pipes identify the
//! child without a discoverable endpoint or a reusable credential.
use std::io;
use std::process::{ChildStdin, ChildStdout};
use std::time::Duration;

pub const AVAILABLE: bool = cfg!(windows);

#[cfg(windows)]
pub fn exchange<T: Send>(
    sibling: &str,
    argument: &str,
    memory_limit: u64,
    timeout: Duration,
    transfer: impl FnOnce(ChildStdin, ChildStdout) -> io::Result<T> + Send,
) -> io::Result<T> {
    use crate::windows_job::Job;
    use std::os::windows::process::CommandExt as _;
    use std::process::{Command, Stdio};

    let deadline = std::time::Instant::now() + timeout;
    let exe = std::env::current_exe()?;
    let directory = exe.parent().ok_or(io::ErrorKind::NotFound)?;
    if std::path::Path::new(sibling).file_name() != Some(sibling.as_ref()) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut command = Command::new(directory.join(sibling));
    command
        .arg(argument)
        .current_dir(directory)
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        // CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS.
        .creation_flags(0x08000000 | 0x00004000);
    if let Some(system_root) = std::env::var_os("SystemRoot") {
        command.env("SystemRoot", system_root);
    }
    let job = Job::new(Some(memory_limit)).map_err(io::Error::other)?;
    let mut child = command.spawn()?;
    // The child has no input until after it is subject to the memory limit.
    if let Err(error) = job.assign(&child) {
        let _ = child.kill();
        let _ = child.wait();
        return Err(io::Error::other(error));
    }
    let stdin = child.stdin.take().expect("piped stdin");
    let stdout = child.stdout.take().expect("piped stdout");
    std::thread::scope(|scope| {
        let (send, receive) = std::sync::mpsc::sync_channel(1);
        let launched = std::thread::Builder::new()
            .name("koru-contained-pipe".into())
            .spawn_scoped(scope, move || {
                let _ = send.send(transfer(stdin, stdout));
            });
        let result = match launched {
            Ok(_) => receive
                .recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
                .map_err(|error| match error {
                    std::sync::mpsc::RecvTimeoutError::Timeout => io::ErrorKind::TimedOut,
                    std::sync::mpsc::RecvTimeoutError::Disconnected => io::ErrorKind::BrokenPipe,
                })
                .and_then(|answer| answer.map_err(|error| error.kind())),
            Err(error) => Err(error.kind()),
        };
        if let Ok(value) = result {
            while std::time::Instant::now() < deadline {
                match child.try_wait() {
                    Ok(Some(status)) if status.success() => return Ok(value),
                    Ok(Some(_)) => return Err(io::ErrorKind::BrokenPipe.into()),
                    Ok(None) => std::thread::sleep(Duration::from_millis(2)),
                    Err(_) => break,
                }
            }
            job.kill();
            let _ = child.wait();
            return Err(io::ErrorKind::TimedOut.into());
        }
        // Release blocked pipe I/O before the scoped thread is joined.
        job.kill();
        let _ = child.wait();
        result.map_err(io::Error::from)
    })
}

#[cfg(not(windows))]
pub fn exchange<T: Send>(
    _sibling: &str,
    _argument: &str,
    _memory_limit: u64,
    _timeout: Duration,
    _transfer: impl FnOnce(ChildStdin, ChildStdout) -> io::Result<T> + Send,
) -> io::Result<T> {
    Err(io::ErrorKind::Unsupported.into())
}
