//! Marathon 2027: the whole service in one program (HTTP server, API, front end and data).
//!
//! Suggested reading order: main.rs -> event_loop.rs -> conns.rs -> http.rs -> router.rs -> assets.rs
//! -> store.rs -> citizens.rs -> model.rs -> receipt.rs -> qr.rs -> jmbg.rs -> date.rs -> crypto.rs

// `unsafe` is allowed in exactly one module, `sys`, where the hand-written system calls live.
#![deny(unsafe_code)]

mod account_api;
mod accounts;
// Test build only: a counting allocator. `unsafe impl GlobalAlloc` cannot be written without
// `unsafe`, so this module is the second exception to the rule above (docs/COUNTERS.md).
#[cfg(test)]
#[allow(unsafe_code)]
mod alloc_count;
mod assets;
mod citizens;
mod client;
mod conns;
mod crc32;
mod crypto;
mod date;
mod errors;
mod event_loop;
mod helpers;
mod http;
mod jmbg;
mod journal;
mod limit;
mod model;
mod pool;
mod prepared;
mod qr;
mod receipt;
mod request;
mod router;
mod sessions;
mod store;
#[allow(unsafe_code)]
mod sys;
mod wire;

use std::net::TcpListener;
use std::panic::{self, AssertUnwindSafe};
use std::sync::Arc;

use pool::ThreadPool;
use store::App;

#[cfg(test)]
#[global_allocator]
static COUNTING: alloc_count::Counting = alloc_count::Counting;

/// `IO=threads` only: the pool's workers.
const WORKERS: usize = 16;
// How many finished handshakes the kernel queues before we accept them. `std` hard-codes 128;
// the kernel silently caps this at /proc/sys/net/core/somaxconn (4096 by default since Linux 5.4).
const BACKLOG: i32 = 4096;
/// How many connections the event loop holds at most, unless `MAX_CONNS` says otherwise.
const DEFAULT_MAX_CONNS: usize = 16_384;
/// The most event loops `LOOPS` may ask for: a typo must not start a hundred thousand threads.
const MAX_LOOPS: usize = 256;
/// The stack of each loop thread after the first (which is the main thread). The loop never
/// recurses and keeps its buffers on the heap; the heavy handlers run on the helpers, which live
/// with the same 256 KB (src/helpers.rs).
const LOOP_STACK: usize = 256 * 1024;
/// Descriptors kept for everything that is not a connection or a loop: the listener, the signalfd,
/// the journal and its lock, /dev/urandom, the standard streams, and the files a journal rewrite
/// opens.
const SPARE_DESCRIPTORS: u64 = 64;

fn main() -> std::io::Result<()> {
    // `--page` prints the joined front end and exits, so its size and hash can be checked
    // without opening the data folder or a socket.
    if std::env::args().nth(1).as_deref() == Some("--page") {
        use std::io::Write;
        return std::io::stdout().write_all(assets::INDEX);
    }
    // Both can be changed without recompiling: ADDR=0.0.0.0:8080 DATA=/srv/marathon ./d2-web-server
    let addr = std::env::var("ADDR").unwrap_or_else(|_| "127.0.0.1:7878".to_string());
    let data = std::env::var("DATA").unwrap_or_else(|_| "data".to_string());

    // Testing only: FAKE_NOW=2027-04-15T09:00 (Belgrade time) starts the clock at that moment.
    // It is read before the state is built, so the first snapshot already carries the skew.
    if let Ok(fake) = std::env::var("FAKE_NOW") {
        let Some(at) = date::parse_local(&fake) else {
            eprintln!("FAKE_NOW must look like 2027-04-15T09:00");
            std::process::exit(2);
        };
        date::set_shift(at - date::now());
        eprintln!("WARNING: FAKE_NOW is set, the clock is shifted by {} seconds (testing only)", date::shift());
    }

    // TRUSTED_PROXY: whose CF-Connecting-IP header is believed (src/client.rs). Exit code 2 if malformed.
    client::configure();

    // IO chooses how connections are served (docs/EVENT_LOOP.md): one event loop (the default)
    // or the pool of 16 threads (`IO=threads`). Both live in one program so that they can be
    // compared on the same build; after that comparison one of them is deleted (#32).
    let threads = match std::env::var("IO").as_deref() {
        Err(_) | Ok("loop") => false,
        Ok("threads") => true,
        Ok(_) => {
            eprintln!("IO must be loop or threads");
            std::process::exit(2);
        }
    };
    // MAX_CONNS: the size of the event loop's connection table. Exit code 2 if malformed.
    let max_conns = match std::env::var("MAX_CONNS") {
        Err(_) => DEFAULT_MAX_CONNS,
        Ok(text) => match text.parse::<usize>() {
            Ok(n) if n > 0 => n,
            _ => {
                eprintln!("MAX_CONNS must be a whole number above 0");
                std::process::exit(2);
            }
        },
    };

    // LOOPS: how many event loops (#31, docs/EVENT_LOOP.md, "Several loops"). Default: one per
    // core this process may run on (`available_parallelism` counts the CPU affinity and a cgroup
    // quota too), so 1 on the one-core reference machine and 16 on the development laptop. A
    // measurement sets it explicitly (`LOOPS=4`), so the load generator keeps cores of its own.
    // Exit code 2 if malformed.
    let loops = match std::env::var("LOOPS") {
        Err(_) => std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1).min(MAX_LOOPS),
        Ok(text) => match text.parse::<usize>() {
            Ok(n) if n > 0 && n <= MAX_LOOPS => n,
            _ => {
                eprintln!("LOOPS must be a whole number from 1 to {}", MAX_LOOPS);
                std::process::exit(2);
            }
        },
    };

    // Open /dev/urandom once, now, so that tokens never need a free file descriptor later.
    if let Err(e) = crypto::init() {
        eprintln!("cannot open /dev/urandom: {}", e);
        return Err(e);
    }

    // `salvage`: a command a person types once, after the server refused a journal that is
    // damaged in the middle (status 3). It never listens on a port. It is an argument and not an
    // environment variable on purpose: a variable could stay set in a service file and salvage
    // at every start. Exit status 0: the server can start now; 3: the journal is foreign; 1:
    // any other error (such as a server holding the folder), and then nothing has changed.
    if std::env::args().nth(1).as_deref() == Some("salvage") {
        if let Err(e) = store::salvage(&data) {
            eprintln!("salvage failed: {}", e);
            std::process::exit(if e.kind() == std::io::ErrorKind::InvalidData { 3 } else { 1 });
        }
        return Ok(());
    }

    // Load the citizens database and replay every registration stored on disk.
    // Exit status 3 means the journal needs a person (damaged, or written by another version);
    // 1 stays for every other start-up error, such as a port in use.
    let app = match App::open(&data) {
        Ok(app) => Arc::new(app),
        Err(e) => {
            eprintln!("cannot start: {}", e);
            std::process::exit(if e.kind() == std::io::ErrorKind::InvalidData { 3 } else { 1 });
        }
    };

    let listener = TcpListener::bind(&addr)?;
    sys::set_backlog(&listener, BACKLOG)?;
    println!("Marathon server listening on http://{}", addr);

    if threads {
        serve_with_threads(listener, app)
    } else {
        let (max_conns, loops) = connection_limit(max_conns, loops)?;
        // SIGINT and SIGTERM stop killing the process: they are blocked and arrive as a readable
        // descriptor that the loop watches like a socket (docs/EVENT_LOOP.md, "Shutdown"). This
        // must come before the helpers start: the blocked set is per thread and a new thread
        // inherits it, and a thread started earlier would keep the default action, so a signal
        // delivered to it would still kill the process at once. No thread exists before this
        // line. `IO=threads` does not get here and keeps dying on the signal, as before.
        let signals = sys::watch_signals(&[sys::SIGINT, sys::SIGTERM])?;
        // The two helper threads take what may wait off the loop (src/helpers.rs): each request
        // they get is answered exactly as a worker of the pool would answer it.
        let handle_app = Arc::clone(&app);
        let poison_app = Arc::clone(&app);
        let helpers = Arc::new(helpers::Helpers::start(
            helpers::HELPERS,
            Arc::new(move |request: &[u8]| helpers::answer(&handle_app, request)),
            Arc::new(move || poison_app.poisoned()),
        ));
        // Loops 1 to n-1 on threads of their own, loop 0 on this one. Each gets a clone of the
        // listener; `main` keeps none, so the socket closes when the last loop drops its clone.
        // The threads are started after `watch_signals`, so they inherit the blocked signals.
        let shared = Arc::new(event_loop::Loops::new(loops, max_conns)?);
        let listener = Arc::new(listener);
        let mut others = Vec::with_capacity(loops - 1);
        for index in 1..loops {
            let (listener, app) = (Arc::clone(&listener), Arc::clone(&app));
            let (helpers, shared) = (Arc::clone(&helpers), Arc::clone(&shared));
            let thread = std::thread::Builder::new()
                .name(format!("loop-{}", index))
                .stack_size(LOOP_STACK)
                .spawn(move || {
                    let ran = panic::catch_unwind(AssertUnwindSafe(|| {
                        event_loop::run(index, listener, app, helpers, shared, None)
                    }));
                    match ran {
                        Ok(Ok(summary)) => summary,
                        // epoll itself failed, or a panic escaped the loop's catch around each
                        // connection: a bug. One loop on the main thread ended the process then;
                        // so does any one of several, rather than serve on with one loop fewer.
                        Ok(Err(e)) => {
                            eprintln!("loop {}: {}", index, e);
                            std::process::exit(1);
                        }
                        Err(_) => std::process::abort(),
                    }
                })?;
            others.push(thread);
        }
        // Returns once a signal came, the requests in flight finished or ran out of time, and
        // every other loop has said that it is over.
        let mut summaries = vec![event_loop::run(0, listener, app, Arc::clone(&helpers), shared, Some(signals))?];
        for thread in others {
            match thread.join() {
                Ok(summary) => summaries.push(summary),
                // Cannot happen: the thread catches its own panics (above).
                Err(_) => std::process::exit(1),
            }
        }
        let (mut in_flight, mut finished) = (0, 0);
        for (index, summary) in summaries.iter().enumerate() {
            println!("loop {}: {} connections", index, summary.accepted);
            in_flight += summary.in_flight;
            finished += summary.finished;
        }
        println!("Shutting down: {} requests were in flight, {} finished", in_flight, finished);
        // Every loop is gone and with it its copy of `helpers`, so this one is the last and
        // `try_unwrap` succeeds. Each helper finishes the job it is running; jobs not started
        // are dropped (their connections are closed already).
        if let Ok(helpers) = Arc::try_unwrap(helpers) {
            helpers.finish();
        }
        // No other thread exists now and nothing touches `App` any more. The journal needs
        // nothing at this point: every record was written and fsynced before its answer was sent.
        // Returning drops the last `App`, which closes the data folder and releases its lock
        // (the kernel would do the same at exit); the exit status is 0.
        Ok(())
    }
}

/// Every connection is a file descriptor, and the usual soft limit (1,024) is far below the
/// table. The soft limit is raised to `wanted` plus the spare descriptors if the hard limit
/// allows; otherwise the table shrinks to what the limit leaves. A tiny limit (a test sets 40)
/// keeps half of it spare.
///
/// Each event loop needs two descriptors of its own (its epoll instance and its mailbox's
/// eventfd), so the limit asked for counts them too. Under a tiny limit the loops may take at most
/// an eighth of it, and fewer loops run than `loops` asked for: 16 loops would hold 32 of the 40
/// descriptors that test leaves, and no connection could be accepted. Returns the size of the
/// table of all loops together and the number of loops, and prints both.
fn connection_limit(wanted: usize, loops: usize) -> std::io::Result<(usize, usize)> {
    let limit = sys::raise_descriptor_limit(wanted as u64 + SPARE_DESCRIPTORS + 2 * loops as u64)?;
    let loops = loops.min((limit / 16).max(1) as usize);
    let spare = (SPARE_DESCRIPTORS + 2 * loops as u64).min(limit / 2);
    let max_conns = wanted.min((limit - spare) as usize);
    println!("Connections: at most {} at a time (descriptor limit {})", max_conns, limit);
    println!("Event loops: {} (LOOPS)", loops);
    Ok((max_conns, loops))
}

/// `IO=threads`: the accept loop and the pool of 16 workers, unchanged from before the event loop.
fn serve_with_threads(listener: TcpListener, app: Arc<App>) -> std::io::Result<()> {
    // Each worker takes one connection, answers one request and closes it.
    let pool = ThreadPool::new(WORKERS, app);

    // `accept` also returns the client's address, at no extra cost; the worker receives it.
    loop {
        match listener.accept() {
            Ok((stream, peer)) => pool.execute(stream, peer),
            Err(e) => {
                // Usually EMFILE: every file descriptor is in use. The connection stays in the
                // kernel's queue, so trying again at once fails again and only burns the CPU.
                // A short pause lets workers finish and free descriptors.
                eprintln!("accept: {}", e);
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        }
    }
}
