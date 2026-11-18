// SPDX-License-Identifier: MPL-2.0

#![cfg(windows)]
use std::io::{self, Read, Write};
use std::time::{Duration, Instant};

fn exchange(mode: &str, timeout: Duration) -> io::Result<[u8; 2]> {
    koru_agent_worker::contained_pipe::exchange(
        "contained-pipe-fixture.exe",
        mode,
        64 * 1024 * 1024,
        timeout,
        |mut stdin, mut stdout| {
            stdin.write_all(b"test")?;
            drop(stdin);
            let mut reply = [0; 2];
            stdout.read_exact(&mut reply)?;
            if stdout.read(&mut [0])? != 0 {
                return Err(io::ErrorKind::InvalidData.into());
            }
            Ok(reply)
        },
    )
}

#[test]
#[ignore = "build the disposable contained-pipe-fixture example beside this test executable"]
fn the_contained_child_can_crash_or_time_out_and_the_next_request_works() {
    let ready = || exchange("good", Duration::from_secs(3)).unwrap();
    assert_eq!(ready(), *b"OK");
    for mode in ["crash", "reply-crash", "trailing", "hang", "reply-hang"] {
        let timeout = if mode.contains("hang") {
            Duration::from_millis(400)
        } else {
            Duration::from_secs(3)
        };
        let started = Instant::now();
        let error = exchange(mode, timeout).unwrap_err();
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "{mode} did not clean up"
        );
        let expected = match mode {
            "hang" | "reply-hang" => io::ErrorKind::TimedOut,
            "trailing" => io::ErrorKind::InvalidData,
            "reply-crash" => io::ErrorKind::BrokenPipe,
            "crash" => io::ErrorKind::UnexpectedEof,
            _ => unreachable!(),
        };
        assert_eq!(error.kind(), expected, "{mode}");
        assert_eq!(ready(), *b"OK", "{mode} poisoned the next request");
    }
}
