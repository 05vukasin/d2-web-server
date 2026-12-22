//! `floor`: the kernel-floor reference server (docs/PROFILING.md).
//!
//! The least any program can do for one request on its own connection: `accept`, one `read`,
//! one `write` of a fixed answer, `close`. Four system calls, no parsing, no allocation after
//! start-up, one thread. What it costs per connection on this machine is (almost all) the
//! kernel's own work for one TCP connection; the gap between it and the real server is the
//! cost of everything this project wrote.
//!
//! It is an instrument, not a design: a client that connects and stays silent blocks it for
//! ever, it answers every request with the same bytes, and it cannot be stopped except by a
//! signal. It is a third binary of the crate (like `src/bin/loadgen/`), so it adds nothing to
//! the server's executable.
//!
//!   ADDR=127.0.0.1:7979 .bin/floor      (or: .bin/floor 127.0.0.1:7979)
//!
//! It reads the address the same way as the server (`ADDR`, default `127.0.0.1:7878`), so the
//! scripts that start a server (`scripts/harness.py`) start it unchanged; an argument wins.

use std::io::{Read, Write};
use std::net::TcpListener;

/// The server's own answer to `GET /api/state` with the current ETag, byte for byte in shape:
/// status line without a reason phrase, `Connection:close`, an 18-character ETag, empty line.
/// 60 bytes, the same count as the real 304, so both send the same packets. The load
/// generator's `state-304` template learns this ETag while priming and gets 304 every time.
const ANSWER: &[u8] = b"HTTP/1.1 304 \r\nConnection:close\r\nETag:\"0000000000000000\"\r\n\r\n";

fn main() {
    let addr = std::env::args()
        .nth(1)
        .or_else(|| std::env::var("ADDR").ok())
        .unwrap_or_else(|| "127.0.0.1:7878".to_string());
    let listener = match TcpListener::bind(&addr) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("floor cannot listen on {addr}: {e}");
            std::process::exit(1);
        }
    };
    println!("floor listening on {addr} answer_bytes={}", ANSWER.len());
    // The request is read once into a buffer on the stack and ignored; a browser-sized request
    // (about 440 bytes) arrives in one segment on loopback. Every error is ignored: a client
    // that went away costs this connection and nothing else.
    let mut buf = [0u8; 4096];
    for stream in listener.incoming() {
        let Ok(mut stream) = stream else { continue };
        let _ = stream.read(&mut buf);
        let _ = stream.write_all(ANSWER);
        // Dropping `stream` closes it.
    }
}
