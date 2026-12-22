//! Thread pool: a fixed number of workers take connections from one shared channel.

use std::net::TcpStream;
use std::panic::{self, AssertUnwindSafe};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;

pub struct ThreadPool {
    sender: mpsc::Sender<TcpStream>,
}

impl ThreadPool {
    /// Starts `size` workers. Each one calls `handler` for every connection it receives.
    pub fn new<F>(size: usize, handler: F) -> ThreadPool
    where
        F: Fn(TcpStream) + Send + Sync + 'static,
    {
        let (sender, receiver) = mpsc::channel::<TcpStream>();
        let receiver = Arc::new(Mutex::new(receiver));
        let handler = Arc::new(handler);

        for id in 0..size {
            let receiver = Arc::clone(&receiver);
            let handler = Arc::clone(&handler);
            thread::Builder::new()
                .name(format!("worker-{}", id))
                .spawn(move || loop {
                    // The lock is released at the end of this statement, before the work starts.
                    let message = receiver.lock().unwrap().recv();
                    let stream = match message {
                        Ok(stream) => stream,
                        Err(_) => break, // channel closed: no more work will come
                    };
                    // If handling panics anyway, the worker survives and takes the next connection.
                    if panic::catch_unwind(AssertUnwindSafe(|| handler(stream))).is_err() {
                        eprintln!("worker-{}: handler panicked, carrying on", id);
                    }
                })
                .expect("cannot start a worker thread");
        }
        ThreadPool { sender }
    }

    /// Hands a connection to the first free worker.
    pub fn execute(&self, stream: TcpStream) {
        if self.sender.send(stream).is_err() {
            eprintln!("pool: no workers left");
        }
    }
}
