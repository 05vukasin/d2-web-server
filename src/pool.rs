//! Thread pool: a fixed number of workers take connections from one shared channel.

use std::io;
use std::net::{SocketAddr, TcpStream};
use std::panic::{self, AssertUnwindSafe};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;

use crate::http;
use crate::store::App;

pub struct ThreadPool {
    /// A connection and the address of the client at its other end.
    sender: mpsc::Sender<(TcpStream, SocketAddr)>,
}

impl ThreadPool {
    /// Starts `size` workers. Each one serves every connection it receives with its own
    /// `http::Worker`, which keeps its own pointer to the current prepared responses.
    pub fn new(size: usize, app: Arc<App>) -> ThreadPool {
        let (sender, receiver) = mpsc::channel::<(TcpStream, SocketAddr)>();
        let receiver = Arc::new(Mutex::new(receiver));

        for id in 0..size {
            let receiver = Arc::clone(&receiver);
            let app = Arc::clone(&app);
            let mut worker = http::Worker::new(Arc::clone(&app));
            thread::Builder::new()
                .name(format!("worker-{}", id))
                .spawn(move || loop {
                    // The lock is released at the end of this statement, before the work starts.
                    let message = receiver.lock().unwrap().recv();
                    let (stream, peer) = match message {
                        Ok(connection) => connection,
                        Err(_) => break, // channel closed: no more work will come
                    };
                    serve_guarded(&app, || worker.serve(stream, peer));
                })
                .expect("cannot start a worker thread");
        }
        ThreadPool { sender }
    }

    /// Hands a connection to the first free worker.
    pub fn execute(&self, stream: TcpStream, peer: SocketAddr) {
        if self.sender.send((stream, peer)).is_err() {
            eprintln!("pool: no workers left");
        }
    }
}

/// The panic policy of the server: one request dies, the server stops only if shared state is
/// poisoned. `serve` handles one connection; this function decides what a panic inside it means.
///
/// - No panic: an I/O error is printed and the worker takes the next connection.
/// - A panic that left every lock clean touched nothing shared. The connection was dropped
///   while the stack unwound (the stream lived inside `serve`), the worker survives and takes
///   the next connection. One input that panics costs one connection, never the site.
/// - A panic while a thread held one of the locks of `App` poisons that lock. The data behind
///   it may be half-changed (a journal line written, the state not yet updated), and every
///   later `unwrap()` on that lock would panic too: the process would stay alive and answer
///   nobody. So the server stops at once with `abort()`, and a restart replays the journal,
///   which holds every change that was ever acknowledged (each line is synced before the change
///   takes effect). `abort()` skips destructors; nothing is lost by that, for the same reason.
///   The systemd unit restarts the service after an abort (`deploy/guest/d2.service`).
///
/// `AssertUnwindSafe` is a promise to the compiler: "if this panics, we check ourselves that
/// nothing shared was left broken". `App::poisoned()` is that check. The message of the panic
/// and its source line are printed by the standard panic hook before either line below.
pub fn serve_guarded(app: &App, serve: impl FnOnce() -> io::Result<()>) {
    match panic::catch_unwind(AssertUnwindSafe(serve)) {
        Ok(Ok(())) => {}
        Ok(Err(e)) => eprintln!("connection: {}", e),
        Err(_) if app.poisoned() => {
            eprintln!("fatal: a request panicked while changing shared state; stopping so that a restart replays the journal");
            std::process::abort();
        }
        Err(_) => eprintln!("a request handler panicked; its connection was dropped, the server carries on"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    /// A panic with no lock held costs that one connection: the same worker, with the same
    /// buffers, answers the next request. (The policy for a poisoned lock is proven in
    /// src/store.rs, `a_panic_under_a_lock_stops_the_server_and_the_journal_brings_it_back`,
    /// because the panic must end a separate process.)
    #[test]
    fn a_panic_with_no_lock_held_costs_one_connection() {
        let dir = std::env::temp_dir().join(format!("d2-pool-{}-panic", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        crate::crypto::init().unwrap(); // a new journal's id is random; every Linux has /dev/urandom
        let app = Arc::new(App::open(dir.to_str().unwrap()).unwrap()); // temp_dir is valid UTF-8 here
        let mut worker = http::Worker::new(Arc::clone(&app));

        serve_guarded(&app, || panic!("a test handler panics with no lock held"));
        assert!(!app.poisoned());

        // The next connection, served by the worker that lived through the panic.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap(); // a free port on loopback
        let addr = listener.local_addr().unwrap();
        let client = std::thread::spawn(move || {
            let mut stream = TcpStream::connect(addr).unwrap();
            stream.write_all(b"GET /api/state HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
            let mut response = Vec::new();
            stream.read_to_end(&mut response).unwrap();
            response
        });
        let (stream, peer) = listener.accept().unwrap();
        serve_guarded(&app, || worker.serve(stream, peer));
        let response = client.join().unwrap();
        assert!(response.starts_with(b"HTTP/1.1 200 "), "{}", String::from_utf8_lossy(&response));
        let _ = std::fs::remove_dir_all(dir);
    }
}
