//! Marathon 2027: the whole service in one program (HTTP server, API, front end and data).
//!
//! Suggested reading order: main.rs -> pool.rs -> http.rs -> router.rs -> assets.rs
//! -> store.rs -> citizens.rs -> model.rs -> receipt.rs -> jmbg.rs -> date.rs -> crypto.rs

// `unsafe` is allowed in exactly one module, `sys`, where the hand-written system calls live.
#![deny(unsafe_code)]

mod assets;
mod citizens;
mod crypto;
mod date;
mod http;
mod jmbg;
mod model;
mod pool;
mod receipt;
mod router;
mod store;
#[allow(unsafe_code)]
mod sys;

use std::net::TcpListener;
use std::sync::Arc;

use pool::ThreadPool;
use store::App;

const WORKERS: usize = 16;
// How many finished handshakes the kernel queues before we accept them. `std` hard-codes 128;
// the kernel silently caps this at /proc/sys/net/core/somaxconn (4096 by default since Linux 5.4).
const BACKLOG: i32 = 4096;

fn main() -> std::io::Result<()> {
    // Both can be changed without recompiling: ADDR=0.0.0.0:8080 DATA=/srv/marathon ./d2-web-server
    let addr = std::env::var("ADDR").unwrap_or_else(|_| "127.0.0.1:7878".to_string());
    let data = std::env::var("DATA").unwrap_or_else(|_| "data".to_string());

    // Load the citizens database and replay every registration stored on disk.
    let app = Arc::new(App::open(&data)?);

    let listener = TcpListener::bind(&addr)?;
    sys::set_backlog(&listener, BACKLOG)?;
    println!("Marathon server listening on http://{}", addr);

    // Each worker takes one connection, answers one request and closes it.
    let pool = ThreadPool::new(WORKERS, move |stream| {
        if let Err(e) = http::serve(stream, |req| router::route(req, &app)) {
            eprintln!("connection: {}", e);
        }
    });

    for stream in listener.incoming() {
        match stream {
            Ok(stream) => pool.execute(stream),
            Err(e) => eprintln!("accept: {}", e),
        }
    }
    Ok(())
}
