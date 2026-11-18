// SPDX-License-Identifier: MPL-2.0

//! Disposable child for the explicitly ignored containment integration test.
use std::io::{Read, Write};

fn main() {
    let mode = std::env::args().nth(1).unwrap_or_default();
    let mut request = [0; 4];
    if std::io::stdin().read_exact(&mut request).is_err() || request != *b"test" {
        std::process::exit(4);
    }
    if mode == "crash" {
        std::process::exit(3);
    }
    if mode != "hang" {
        let mut pipe = std::io::stdout().lock();
        pipe.write_all(if mode == "trailing" { b"OK?" } else { b"OK" })
            .unwrap();
        pipe.flush().unwrap();
    }
    match mode.as_str() {
        "hang" | "reply-hang" => loop {
            std::thread::park();
        },
        "reply-crash" => std::process::exit(3),
        "good" | "trailing" => {}
        _ => std::process::exit(4),
    }
}
