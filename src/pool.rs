//! Thread pool: a fixed number of workers take connections from one shared channel.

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
                    // If handling panics anyway, the worker survives and takes the next connection.
                    match panic::catch_unwind(AssertUnwindSafe(|| worker.serve(stream, peer))) {
                        Ok(Ok(())) => {}
                        Ok(Err(e)) => eprintln!("connection: {}", e),
                        Err(_) => eprintln!("worker-{}: handler panicked, carrying on", id),
                    }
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
