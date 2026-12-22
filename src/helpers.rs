//! Helper threads: the work that may wait, taken off the event loop (docs/EVENT_LOOP.md,
//! "Helper threads").
//!
//! The loop (src/event_loop.rs) answers everybody from one thread, so it must never wait: while
//! it does, nobody is served. The prepared answers take microseconds, but a few requests must
//! wait for the disk (a registration: the journal write and its fsync) or burn about half a second
//! of CPU (the password hash of a log-in or a sign-up). The loop hands exactly those to one of
//! `HELPERS` threads here and goes on answering everybody else.
//!
//! ```text
//!  loop thread                                         helper thread
//!  request complete, router::needs_helper says yes
//!  Job { token, request bytes, client, mailbox } --queue (at most QUEUE)--> recv
//!  connection: Handling, no deadline, watched for nothing           parse, route, answer
//!                                                                   (the fsync or the hash is here)
//!                                       <--mailbox.put(token, answer)-- push to the list, write the eventfd
//!  epoll_wait: the eventfd is readable
//!  take_all: every finished answer
//!  token still names a live connection? write the answer : drop it
//! ```
//!
//! Who owns what. The job owns a copy of the request bytes (a `Vec` moved into it); the helper
//! never sees the loop's buffers nor the socket. The answer comes back as an `Output` that the
//! helper built and hands over. The socket stays in the loop's table the whole time: only the
//! loop ever reads or writes a socket. `App` is shared through an `Arc` and guarded by its own
//! locks, which were made for many threads.
//!
//! One `Helpers` can serve several loops (#31, one loop per core): each loop makes its own
//! `Mailbox`, and every job carries the mailbox of the loop it came from (`reply_to`).

use std::collections::VecDeque;
use std::io;
use std::panic::{self, AssertUnwindSafe};
use std::sync::{Arc, Condvar, LazyLock, Mutex};
use std::thread::{self, JoinHandle};

use crate::conns::Output;
use crate::prepared::{self, Reader};
use crate::request::{self, Method, Parsed, Request};
use crate::store::App;
use crate::{errors, http, limit, sys};

/// How many helper threads. Two, because the work that waits is of two kinds and each has its own
/// gate in the store: password hashes run one at a time (`App::hash_gate`) and journal writes one
/// at a time (the state write lock held across the fsync). With one helper a registration would
/// wait behind a log-in's half second of hashing; with two, one can hash while the other writes.
/// A third would only wait at one of those two gates, holding a stack for nothing.
pub const HELPERS: usize = 2;
/// The most jobs waiting for a helper. A full queue is answered at once with `busy()`, so a flood
/// of log-ins costs at most this many small jobs of memory (48 B each), never an unbounded list. 1,024 log-ins
/// are about eight minutes of hashing, far beyond any client's patience.
pub const QUEUE: usize = 1024;
/// A helper's stack. The handlers keep their data on the heap (strings, vectors); 256 KB is
/// plenty, and only the pages a helper touches count as memory.
const STACK: usize = 256 * 1024;

static BUSY: LazyLock<Vec<u8>> = LazyLock::new(|| {
    let mut out = Vec::new();
    prepared::begin(&mut out, 503);
    prepared::header(&mut out, "Content-Type", "application/json");
    prepared::header(&mut out, "Retry-After", "1");
    prepared::end(&mut out, 503, br#"{"error":"busy"}"#);
    out
});

/// The answer when the queue is full: `503 {"error":"busy"}` with `Retry-After: 1`. Built once by
/// the writer of every other response; the page shows its generic text for an unknown code.
pub fn busy() -> &'static [u8] {
    &BUSY
}

/// Where helpers leave the answers for one loop: a locked list, plus the eventfd that wakes the
/// loop out of `epoll_wait`.
pub struct Mailbox {
    done: Mutex<Vec<(u64, Output)>>,
    waker: sys::Waker,
}

impl Mailbox {
    pub fn new() -> io::Result<Mailbox> {
        Ok(Mailbox { done: Mutex::new(Vec::new()), waker: sys::Waker::new()? })
    }

    /// A helper's finished answer for the connection `token`. The lock covers only the push
    /// (it can fail only when memory runs out, which aborts, so the lock is never poisoned);
    /// the wake-up comes after it, so the loop never finds the eventfd readable and the list empty
    /// for good.
    pub fn put(&self, token: u64, output: Output) {
        self.done.lock().unwrap().push((token, output));
        self.waker.wake();
    }

    /// Every answer put so far, swapped into `into` (which must be empty), so the lock is held for
    /// a pointer swap and never while the loop writes to a socket. The eventfd is reset first: an
    /// answer put after the reset wakes the loop again, so none is ever left unannounced.
    pub fn take_all(&self, into: &mut Vec<(u64, Output)>) {
        debug_assert!(into.is_empty());
        self.waker.drain();
        std::mem::swap(&mut *self.done.lock().unwrap(), into);
    }

    pub fn waker(&self) -> &sys::Waker {
        &self.waker
    }
}

/// One request for a helper: the connection's token, the request's bytes, the client's key for
/// the rate limits (src/client.rs, `client::key`), and where to answer.
pub struct Job {
    pub token: u64,
    pub request: Vec<u8>,
    pub client: u64,
    pub reply_to: Arc<Mailbox>,
}

/// What a helper does with the bytes of one request from one client: build the bytes of its answer.
pub type Handle = Arc<dyn Fn(&[u8], u64) -> Output + Send + Sync>;
/// Asked after a handler panicked: did the panic leave the shared state poisoned (`App::poisoned`)?
pub type Poisoned = Arc<dyn Fn() -> bool + Send + Sync>;

/// The jobs waiting for a helper, oldest first. A plain list under a lock, not a channel of `std`:
/// `mpsc::sync_channel(QUEUE)` reserves room for all QUEUE jobs at start (48 kB that an idle
/// server never uses), and the executable was 13 kB larger with it. This list grows only when
/// jobs really wait, and never beyond QUEUE.
struct Queue {
    jobs: VecDeque<Job>,
    /// Set by `finish`: no new jobs, and the helpers stop once the list is empty.
    closed: bool,
}

/// What the loop and the helpers share. A helper with nothing to do sleeps on `ready`, and each
/// `submit` wakes one of them. Every lock of `queue` covers only a push or a pop, which cannot
/// panic (memory running out aborts), so the lock is never poisoned and `unwrap` cannot fail.
struct Shared {
    queue: Mutex<Queue>,
    ready: Condvar,
}

pub struct Helpers {
    shared: Arc<Shared>,
    threads: Vec<JoinHandle<()>>,
}

impl Helpers {
    /// Starts `count` threads named `helper-0`, `helper-1`, ... that take jobs from one bounded
    /// queue, oldest first.
    pub fn start(count: usize, handle: Handle, poisoned: Poisoned) -> Helpers {
        let queue = Queue { jobs: VecDeque::new(), closed: false };
        let shared = Arc::new(Shared { queue: Mutex::new(queue), ready: Condvar::new() });
        let mut threads = Vec::with_capacity(count);
        for id in 0..count {
            let shared = Arc::clone(&shared);
            let handle = Arc::clone(&handle);
            let poisoned = Arc::clone(&poisoned);
            let thread = thread::Builder::new()
                .name(format!("helper-{}", id))
                .stack_size(STACK)
                .spawn(move || work(&shared, &handle, &poisoned))
                .expect("cannot start a helper thread");
            threads.push(thread);
        }
        Helpers { shared, threads }
    }

    /// Queues a job without waiting for anything but the short lock. `Err(job)` when QUEUE jobs
    /// already wait: the loop then answers `busy()` itself.
    pub fn submit(&self, job: Job) -> Result<(), Job> {
        let mut queue = self.shared.queue.lock().unwrap();
        if queue.closed || queue.jobs.len() >= QUEUE {
            return Err(job);
        }
        queue.jobs.push_back(job);
        drop(queue);
        self.shared.ready.notify_one();
        Ok(())
    }

    /// At shutdown, once the loop is gone: closes the queue, drops the jobs that no helper has
    /// started, and waits until each helper has finished the job it is running. A dropped job's
    /// connection is already closed, so nobody waits for its answer, and its request changed
    /// nothing. Waiting for the rest is bounded by one job: one fsync, or one password hash
    /// (about half a second). Waiting for all 1,024 queued log-ins would take minutes.
    pub fn finish(self) {
        let mut queue = self.shared.queue.lock().unwrap();
        queue.closed = true;
        queue.jobs.clear();
        drop(queue);
        self.shared.ready.notify_all();
        for thread in self.threads {
            let _ = thread.join();
        }
    }
}

/// The next job, or None once the queue is closed and empty. Sleeps while there is nothing to do.
fn next_job(shared: &Shared) -> Option<Job> {
    let mut queue = shared.queue.lock().unwrap();
    loop {
        if let Some(job) = queue.jobs.pop_front() {
            return Some(job);
        }
        if queue.closed {
            return None;
        }
        // Releases the lock while asleep and takes it again on waking. A wake-up can come without
        // a job (another helper was faster), hence the loop.
        queue = shared.ready.wait(queue).unwrap();
    }
}

/// The body of one helper thread: take a job, answer it, put the answer in its mailbox, repeat
/// until the queue is closed.
///
/// A helper must answer every job it takes, a panicking one too: the connection waits in state
/// `Handling` with no deadline, so a missing answer would hold it for ever. The panic policy is
/// that of `stop_if_poisoned`: the client gets the fixed 500, and if the panic left a lock of the
/// shared state poisoned, the server stops so that a restart replays the journal.
fn work(shared: &Shared, handle: &Handle, poisoned: &Poisoned) {
    // The lock is released inside `next_job`, before the work starts.
    while let Some(job) = next_job(shared) {
        let (output, panicked) = match panic::catch_unwind(AssertUnwindSafe(|| handle(&job.request, job.client))) {
            Ok(output) => (output, false),
            Err(_) => (Output::Static(errors::for_status(500)), true),
        };
        job.reply_to.put(job.token, output);
        if panicked {
            stop_if_poisoned(poisoned());
            eprintln!("a request handler panicked on a helper thread; its client gets 500, the helper carries on");
        }
    }
}

/// The panic policy of the server: one request dies, the server stops only if shared state is
/// poisoned. The loop (`advance_guarded` in src/event_loop.rs) and a helper (`work` above) catch a
/// panic around one request, answer the fixed 500 if they still can, and then call this with
/// `App::poisoned()`.
///
/// - A panic that left every lock clean touched nothing shared. The request's own data was
///   dropped while the stack unwound; the thread carries on with the next one. One input that
///   panics costs one connection, never the site.
/// - A panic while a thread held one of the locks of `App` poisons that lock. The data behind
///   it may be half-changed (a journal line written, the state not yet updated), and every later
///   `unwrap()` on that lock would panic too: the process would stay alive and answer nobody. So
///   the server stops at once with `abort()`, and a restart replays the journal, which holds every
///   change that was ever acknowledged (each line is synced before the change takes effect).
///   `abort()` skips destructors; nothing is lost by that, for the same reason. The systemd unit
///   restarts the service after an abort (`deploy/guest/d2.service`).
///
/// `AssertUnwindSafe` at the two catches is a promise to the compiler: "if this panics, we check
/// ourselves that nothing shared was left broken". `App::poisoned()` is that check. The message of
/// the panic and its source line are printed by the standard panic hook before the line below.
pub fn stop_if_poisoned(poisoned: bool) {
    if poisoned {
        eprintln!("fatal: a request panicked while changing shared state; stopping so that a restart replays the journal");
        std::process::abort();
    }
}

/// The handle `main` gives the helpers: the answer to one complete request
/// (`http::answer_dynamic`), the same function the loop calls for what does not wait.
///
/// The request is parsed again from its bytes. That costs about a microsecond, next to the
/// milliseconds of the work itself, and it spares an owned copy of every parsed field.
///
/// The loop has already spent the request's token (src/limit.rs). A failed guess costs
/// `limit::PENALTY` more, charged here because only the answer tells (`failed_guess`).
pub fn answer(app: &App, request: &[u8], client: u64) -> Output {
    let Parsed::Complete(req) = request::parse(request) else {
        // Impossible: the loop parsed these very bytes as a complete request, and parsing
        // depends on nothing else. Answered rather than panicking all the same.
        return Output::Static(errors::for_status(500));
    };
    // The set is needed only for the rare prepared target that reaches `answer_dynamic`; a
    // reader made per job is one lock and one pointer copy.
    let mut reader = Reader::new(&app.published);
    let set = reader.current(&app.published);
    let mut out = Vec::new();
    http::answer_dynamic(&req, app, set, &mut out);
    if failed_guess(&req, &out) {
        limit::penalise(client, limit::Class::of(&req));
    }
    Output::Owned(out.into_boxed_slice())
}

/// Whether an answer tells a guesser "wrong": a POST answered 403 (a name that does not match
/// the JMBG, a wrong cancellation code, a wrong password), or a lookup that found nothing (200
/// with the empty list). A 409 (`full`, `day_taken`) is not one: honest visitors get those.
fn failed_guess(req: &Request, answer: &[u8]) -> bool {
    if req.method != Method::Post {
        return false;
    }
    // The status code is always bytes 9 to 11: `HTTP/1.1 403 ` (src/prepared.rs, `begin`).
    let status = answer.get(9..12);
    status == Some(&b"403"[..]) || (req.path == "/api/lookup" && status == Some(&b"200"[..]) && answer.ends_with(b"\r\n\r\n[]"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;
    use std::time::Duration;

    const MAILBOX: u64 = 7;

    fn never_poisoned() -> Poisoned {
        Arc::new(|| false)
    }

    /// The mailbox and an epoll that watches its eventfd, as the loop does.
    fn mailbox() -> (Arc<Mailbox>, sys::Epoll) {
        let mailbox = Arc::new(Mailbox::new().unwrap());
        let epoll = sys::Epoll::new().unwrap();
        epoll.add(mailbox.waker().as_fd(), sys::READABLE, MAILBOX).unwrap();
        (mailbox, epoll)
    }

    fn job(token: u64, request: &[u8], mailbox: &Arc<Mailbox>) -> Job {
        Job { token, request: request.to_vec(), client: 1, reply_to: Arc::clone(mailbox) }
    }

    /// Waits on epoll as the loop does until `n` answers have arrived.
    fn collect(mailbox: &Mailbox, epoll: &mut sys::Epoll, n: usize) -> Vec<(u64, Output)> {
        let mut all = Vec::new();
        while all.len() < n {
            assert_eq!(epoll.wait(5000).unwrap(), 1, "no wake-up within 5 s");
            let event = epoll.event(0);
            assert!(event.token == MAILBOX && event.readable);
            let mut some = Vec::new();
            mailbox.take_all(&mut some);
            all.append(&mut some);
        }
        all
    }

    #[test]
    fn answer_arrives_in_the_mailbox_and_wakes() {
        let (mailbox, mut epoll) = mailbox();
        let handle: Handle = Arc::new(|request: &[u8], _: u64| Output::Owned(request.iter().rev().copied().collect()));
        let helpers = Helpers::start(1, handle, never_poisoned());
        assert!(helpers.submit(job(42, b"abc", &mailbox)).is_ok());
        let got = collect(&mailbox, &mut epoll, 1);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].0, 42);
        assert_eq!(got[0].1.bytes(), b"cba");
        // `take_all` reset the eventfd: with nothing new, epoll reports nothing.
        assert_eq!(epoll.wait(0).unwrap(), 0);
        helpers.finish();
    }

    #[test]
    fn a_panicking_job_still_answers() {
        let (mailbox, mut epoll) = mailbox();
        let handle: Handle = Arc::new(|request: &[u8], _: u64| {
            if request == b"panic" {
                panic!("a test handler panics");
            }
            Output::Static(b"fine")
        });
        // One helper, so the second answer proves that the same thread carried on.
        let helpers = Helpers::start(1, handle, never_poisoned());
        assert!(helpers.submit(job(1, b"panic", &mailbox)).is_ok());
        assert!(helpers.submit(job(2, b"next", &mailbox)).is_ok());
        let got = collect(&mailbox, &mut epoll, 2);
        assert_eq!((got[0].0, got[0].1.bytes()), (1, errors::for_status(500)));
        assert!(got[0].1.bytes().starts_with(b"HTTP/1.1 500 "));
        assert_eq!((got[1].0, got[1].1.bytes()), (2, &b"fine"[..]));
        helpers.finish();
    }

    /// Both helpers are held inside a job, so the queue fills: QUEUE + HELPERS jobs are taken
    /// and the next one is refused.
    #[test]
    fn full_queue_is_reported() {
        let (mailbox, mut epoll) = mailbox();
        let (started_tx, started) = mpsc::channel::<()>();
        let (release, release_rx) = mpsc::channel::<()>();
        let started_tx = Mutex::new(started_tx);
        let release_rx = Mutex::new(release_rx);
        let handle: Handle = Arc::new(move |_: &[u8], _: u64| {
            started_tx.lock().unwrap().send(()).unwrap();
            release_rx.lock().unwrap().recv().unwrap();
            Output::Empty
        });
        let helpers = Helpers::start(HELPERS, handle, never_poisoned());
        for token in 0..HELPERS as u64 {
            assert!(helpers.submit(job(token, b"", &mailbox)).is_ok());
        }
        for _ in 0..HELPERS {
            started.recv_timeout(Duration::from_secs(5)).expect("a helper did not start its job");
        }
        for token in 0..QUEUE as u64 {
            assert!(helpers.submit(job(100 + token, b"", &mailbox)).is_ok(), "job {} refused", token);
        }
        let refused = helpers.submit(job(9999, b"", &mailbox));
        assert!(matches!(refused, Err(Job { token: 9999, .. })));

        for _ in 0..QUEUE + HELPERS {
            release.send(()).unwrap();
        }
        let got = collect(&mailbox, &mut epoll, QUEUE + HELPERS);
        assert_eq!(got.len(), QUEUE + HELPERS);
        helpers.finish();
    }

    #[test]
    fn finish_waits_for_the_running_job_and_drops_the_rest() {
        let (mailbox, _epoll) = mailbox();
        let done = Arc::new(AtomicBool::new(false));
        let seen = Arc::clone(&done);
        let (started_tx, started) = mpsc::channel::<()>();
        let started_tx = Mutex::new(started_tx);
        let handle: Handle = Arc::new(move |_: &[u8], _: u64| {
            started_tx.lock().unwrap().send(()).unwrap();
            std::thread::sleep(Duration::from_millis(200));
            seen.store(true, Ordering::SeqCst);
            Output::Empty
        });
        let helpers = Helpers::start(1, handle, never_poisoned());
        assert!(helpers.submit(job(5, b"", &mailbox)).is_ok());
        // The second job waits in the queue behind the first: `finish` drops it.
        assert!(helpers.submit(job(6, b"", &mailbox)).is_ok());
        started.recv_timeout(Duration::from_secs(5)).expect("the helper did not start its job");
        helpers.finish();
        assert!(done.load(Ordering::SeqCst));
        let mut got = Vec::new();
        mailbox.take_all(&mut got);
        assert_eq!(got.len(), 1, "only the running job is answered");
        assert_eq!(got[0].0, 5);
    }

    #[test]
    fn busy_is_a_complete_503() {
        let text = std::str::from_utf8(busy()).unwrap();
        assert!(text.starts_with("HTTP/1.1 503 "), "{}", text);
        assert!(text.contains("Retry-After:1\r\n") || text.contains("Retry-After: 1\r\n"), "{}", text);
        assert!(text.ends_with("\r\n\r\n{\"error\":\"busy\"}"), "{}", text);
    }
}
