//! The readiness loop: one thread serves many connections (docs/EVENT_LOOP.md).
//!
//! A blocking server parks one thread inside `read` per connection, so a few clients that connect
//! and say nothing hold all of its threads (the thread pool this program had until #32: 16 of them).
//! Here one thread sleeps in `epoll_wait` on all sockets at once, and the kernel wakes it only for those that have something
//! to do. A silent connection is then one entry in the connection table (src/conns.rs), not a
//! thread.
//!
//! Each connection is in one of these states (`conns::State`):
//!
//! ```text
//! accept -> Reading --request complete--> answer ----------> write --all sent--> close
//!             |  |  \                                       ^     \--would block--> Writing --all sent--> close
//!             |  |   \--needs a helper--> Handling --answer--/
//!             |  |                           \--error or hang-up--> close
//!             |   \--request invalid--> fixed error answer, shut down our side -> Draining -> close
//!             \--client closed, error or deadline--> close
//! ```
//!
//! Reading it from the top: `run` sets up, `turn` is one sleep and everything that follows it,
//! `accept_some` takes new connections, `advance` moves one connection as far as it can go
//! without waiting, `hand_off` and `deliver` take a request to a helper thread and its answer
//! back, and `write_some` is the one place that writes to a socket.
//!
//! Level-triggered epoll, chosen on purpose: the kernel reports a socket on every `epoll_wait`
//! for as long as it is ready, so the loop may read once per wake-up and never lose an event.
//! (Edge-triggered would report only the change and force reading until `WouldBlock` every time,
//! with a lost connection as the price of one forgotten read.) The price of level triggering is
//! that the interest must always match the state: a connection that is not being read must not
//! be watched for "readable", or `epoll_wait` returns at once, for ever (`interest` below).
//!
//! Nothing on this thread may wait, except `epoll_wait` itself. A request whose answer can wait
//! (a registration's `fsync`, the password hash of a log-in, a lock held across either) goes to a
//! helper thread (src/helpers.rs, `router::needs_helper`); the loop keeps only the answers that are
//! prepared or merely chosen.
//!
//! SIGINT and SIGTERM arrive through a descriptor too (`sys::Signals`, a signalfd), in the same
//! `epoll_wait` as the sockets. The loop then shuts down in order (`begin_shutdown`): it stops
//! accepting, closes the connections that have asked for nothing, gives the requests already
//! under way at most GRACE_SECS to finish, and returns; `main` waits for the helpers and exits 0.
//!
//! Several loops (#31, `LOOPS`): each runs this same code on a thread of its own, with its own
//! epoll instance, connection table, deadline queue, buffers, mailbox, table of read buckets
//! and count of open connections per client (src/limit.rs: both per loop, without a lock). They
//! share the one
//! listening socket (registered in every epoll instance with EPOLLEXCLUSIVE, so a new connection
//! wakes one loop, not all), `App`, the helpers, and `Loops` below: the mailboxes, a count of the
//! open connections of all loops together, and the number of signals seen. A connection stays on
//! the loop that accepted it until it is closed.

use std::io::{self, ErrorKind, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Shutdown, TcpListener, TcpStream};
use std::os::fd::AsFd;
use std::panic::{self, AssertUnwindSafe};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use crate::conns::{Conns, Output, State};
use crate::helpers::{self, Helpers, Job, Mailbox};
use crate::prepared::Reader;
use crate::request::{self, Parsed};
use crate::store::App;
use crate::limit::{self, Class};
use crate::{client, date, errors, http, router, sys};

/// The whole request must arrive within this many seconds of accept; partial data does not
/// extend it. While an answer is being written, each write the client accepts gives this much
/// again, and a connection that is draining gets it once.
pub const DEADLINE_SECS: u32 = 5;
/// The most connections taken per wake-up of the listener. The rest are reported again by the
/// next `epoll_wait` (level-triggered), so the loop also serves the connections it already has.
const ACCEPT_BATCH: usize = 64;
/// The token of the listening socket. The table never hands out tokens this high (conns.rs,
/// `RESERVED`).
const TOKEN_LISTENER: u64 = u64::MAX;
/// The token of this loop's mailbox: its eventfd is readable when a helper has left answers.
const TOKEN_WAKER: u64 = u64::MAX - 1;
/// The token of the signalfd: readable when SIGINT or SIGTERM has arrived.
const TOKEN_SIGNAL: u64 = u64::MAX - 2;
/// After SIGINT or SIGTERM, the requests already under way get at most this many seconds to
/// finish. Short on purpose: a restart keeps the site away for at least this long when a client
/// holds a request open, and systemd's own patience (`TimeoutStopSec=10`) is far above it.
pub const GRACE_SECS: u64 = 2;
/// The longest loop 0 sleeps while it waits for the final moment (`App::close_if_due`): an hour,
/// so the wait always fits the i32 of `epoll_wait`, and an idle server wakes once an hour
/// until the last race has closed, then never again for it.
const FINAL_WAIT_SECS: i64 = 3600;
/// The output buffer keeps its memory between requests up to this much, and starts with the
/// smaller amount: one larger answer (a long list) gives its memory back afterwards instead of
/// pinning it for good, and every answer except the longest lists fits in the start.
const OUT_KEEP: usize = 16 * 1024;
const OUT_START: usize = 4 * 1024;

/// What every loop shares with the others, besides `App` and the helpers. Made once by `main`.
pub struct Loops {
    /// Every loop's mailbox, by loop number. Loop `i` registers `mailboxes[i]` in its own epoll;
    /// loop 0 wakes the others through theirs when a signal arrives, and they wake loop 0 through
    /// its own when their part of the shutdown is over.
    mailboxes: Vec<Arc<Mailbox>>,
    /// MAX_CONNS: the most connections open at once, in all loops together.
    max_conns: usize,
    /// How many places of `max_conns` the loops hold now (`take_place`). Never below the number
    /// of connections really open, so the total can never exceed `max_conns`.
    open: AtomicUsize,
    /// How many signals loop 0 has read: 0 while serving, 1 during the shutdown, 2 means "now".
    signals: AtomicU32,
    /// How many of loops 1 to n-1 have finished their part of the shutdown.
    over: AtomicUsize,
}

impl Loops {
    /// The shared part of `count` loops, with a mailbox for each.
    pub fn new(count: usize, max_conns: usize) -> io::Result<Loops> {
        let mut mailboxes = Vec::with_capacity(count);
        for _ in 0..count {
            mailboxes.push(Arc::new(Mailbox::new()?));
        }
        Ok(Loops { mailboxes, max_conns, open: AtomicUsize::new(0), signals: AtomicU32::new(0), over: AtomicUsize::new(0) })
    }

    pub fn count(&self) -> usize {
        self.mailboxes.len()
    }
}

/// What one loop tells `main` once it has stopped.
pub struct Summary {
    /// Connections this loop accepted in its whole life (`loop <i>: <n> connections`).
    pub accepted: u64,
    /// Connections it was still serving when the shutdown began.
    pub in_flight: usize,
    /// Of those, how many ended during the grace period: answered, or closed by their client.
    pub finished: usize,
}

/// Loop number `index` of `shared.count()`: serves `listener`, handing the requests that can wait
/// to `helpers`, until the shutdown is over (`begin_shutdown`, `finished`). Only loop 0 gets
/// `signals`: it reads SIGINT and SIGTERM and tells the others. Returns what the loop counted;
/// every connection still open is closed by then. An error means `epoll` itself failed, a bug.
/// All loops share one `Helpers`: every job names the mailbox of the loop it came from.
pub fn run(
    index: usize,
    listener: Arc<TcpListener>,
    app: Arc<App>,
    helpers: Arc<Helpers>,
    shared: Arc<Loops>,
    signals: Option<sys::Signals>,
) -> io::Result<Summary> {
    // `accept` must answer "nobody is waiting" instead of waiting itself. The flag belongs to the
    // socket, so every loop setting it again changes nothing; it is here so `run` needs no
    // promise from its caller.
    listener.set_nonblocking(true)?;
    let mut server = Loop::new(index, listener, signals, app, helpers, shared)?;
    while !server.finished() {
        server.turn()?;
    }
    let left = server.left.unwrap_or(0); // set by `finished`
    Ok(Summary { accepted: server.accepted, in_flight: server.in_flight, finished: server.in_flight - left })
}

/// Everything the loop owns. Every buffer is made once, here; serving a prepared answer
/// allocates nothing (`a_prepared_answer_on_the_loop_allocates_nothing` below).
struct Loop {
    /// This loop's number: 0 runs on the main thread and reads the signals.
    index: usize,
    epoll: sys::Epoll,
    /// This loop's own clone of the one listening socket. None from the moment the shutdown
    /// began: it was removed from epoll and dropped, and when the last loop has dropped its
    /// clone the socket is closed, so the kernel refuses every new connection at once. Holding a
    /// clone until then also means the descriptor number can never be reused under this loop.
    listener: Option<Arc<TcpListener>>,
    /// SIGINT and SIGTERM, as a readable descriptor (src/sys.rs). Loop 0 only.
    signals: Option<sys::Signals>,
    /// What all loops share: mailboxes, the connection count, the signals seen.
    shared: Arc<Loops>,
    /// How many signals this loop has acted on (`follow_stop`).
    signals_seen: u32,
    /// Set when the shutdown began: when the grace period ends, as time since `start`. A second
    /// signal sets it to now, which ends the loop at once.
    stop_at: Option<Duration>,
    /// How many connections were still being served when the shutdown began.
    in_flight: usize,
    /// Set when this loop's part of the shutdown is over: how many connections were still open
    /// then (they were closed at that moment).
    left: Option<usize>,
    /// Connections accepted since start, printed at shutdown: proof that every loop gets work.
    accepted: u64,
    /// How many places of `shared.open` this loop holds (`take_place`, `release_places`).
    counted: usize,
    conns: Conns,
    app: Arc<App>,
    /// The loop's own pointer to the current prepared responses (src/prepared.rs).
    reader: Reader,
    /// Every read lands here first. A request that arrives whole (nearly all) is parsed and
    /// answered straight from this buffer and never copied.
    scratch: Box<[u8]>,
    /// An answer built for one request (`http::answer_dynamic`).
    out: Vec<u8>,
    /// `TRUSTED_PROXY`, read once (src/client.rs).
    proxy: Option<IpAddr>,
    /// This loop's own bucket per client for reads (src/limit.rs, docs/HTTP.md "Rate limits"):
    /// no lock, because no other thread ever touches it. None when `LIMITS=off`.
    reads: Option<Box<limit::Table>>,
    /// The threads that answer what may wait, and where they leave the answers for this loop.
    helpers: Arc<Helpers>,
    mailbox: Arc<Mailbox>,
    /// The answers taken out of the mailbox in one round. Kept between rounds, so after the first
    /// few answers taking them allocates nothing.
    finished: Vec<(u64, Output)>,
    /// The clock of the deadlines: whole seconds since `start`, read once per wake-up.
    start: Instant,
    now: u32,
    /// The same moment in milliseconds: the clock of `reads`.
    now_ms: u64,
    /// Trouble is counted, not printed per connection: a write to the terminal can block, and a
    /// flood would turn into a flood of lines. `report` prints one line at most once per second.
    accept_failures: u64,
    refused: u64,
    /// Connections closed at accept because their client held `limit::PER_CLIENT` already.
    crowded: u64,
    panics: u64,
    /// Requests answered 503 because the helpers' queue was full.
    busy: u64,
    /// Requests this loop answered 429 (src/limit.rs), and, on loop 0, the changes the helpers
    /// refused with the server-wide limit.
    limited: u64,
    changes_limited: u64,
    reported_at: u32,
}

impl Loop {
    fn new(
        index: usize,
        listener: Arc<TcpListener>,
        signals: Option<sys::Signals>,
        app: Arc<App>,
        helpers: Arc<Helpers>,
        shared: Arc<Loops>,
    ) -> io::Result<Loop> {
        let epoll = sys::Epoll::new()?;
        // As large as the whole limit: `take_place` keeps the total of all loops under it,
        // and a table only grows when connections really arrive.
        let mut conns = Conns::new(shared.max_conns);
        conns.set_gate(limit::gate());
        let mailbox = Arc::clone(&shared.mailboxes[index]);
        if shared.count() > 1 {
            // Every loop waits on the same socket. EPOLLEXCLUSIVE asks the kernel to wake only
            // one of the epoll instances that have a thread waiting in them for each new
            // connection, instead of all of them ("thundering herd", docs/EVENT_LOOP.md). The
            // kernel refuses to modify such an entry, and this code never does; it is only removed.
            epoll.add_shared(listener.as_fd(), TOKEN_LISTENER)?;
        } else {
            // One loop has nobody to share with: the plain entry needs no kernel support.
            epoll.add(listener.as_fd(), sys::READABLE, TOKEN_LISTENER)?;
        }
        epoll.add(mailbox.waker().as_fd(), sys::READABLE, TOKEN_WAKER)?;
        if let Some(signals) = &signals {
            epoll.add(signals.as_fd(), sys::READABLE, TOKEN_SIGNAL)?;
        }
        Ok(Loop {
            index,
            epoll,
            listener: Some(listener),
            signals,
            signals_seen: 0,
            stop_at: None,
            in_flight: 0,
            left: None,
            accepted: 0,
            counted: 0,
            conns,
            shared,
            reader: Reader::new(&app.published),
            app,
            scratch: vec![0u8; request::REQUEST_BUFFER].into_boxed_slice(),
            out: Vec::with_capacity(OUT_START),
            proxy: client::trusted_proxy(),
            reads: limit::reads_table(),
            helpers,
            mailbox,
            finished: Vec::new(),
            start: Instant::now(),
            now: 0,
            now_ms: 0,
            accept_failures: 0,
            refused: 0,
            crowded: 0,
            panics: 0,
            busy: 0,
            limited: 0,
            changes_limited: 0,
            reported_at: 0,
        })
    }

    /// One round: sleep until a socket is ready or the earliest deadline is due, handle what is
    /// ready, close what has expired.
    fn turn(&mut self) -> io::Result<()> {
        let timeout = self.timeout_ms();
        let ready = self.epoll.wait(timeout)?;
        // One clock reading per wake-up (vDSO, no system call) serves the deadlines and the limits.
        let elapsed = self.start.elapsed();
        self.now = elapsed.as_secs() as u32;
        self.now_ms = elapsed.as_millis() as u64;
        // Loop 0 may have read a signal and woken this loop through its mailbox. Checked before
        // the events, so that a loop told to stop does not accept in this round.
        self.follow_stop();
        for i in 0..ready {
            let event = self.epoll.event(i);
            if event.token == TOKEN_LISTENER {
                self.accept_some();
            } else if event.token == TOKEN_WAKER {
                self.deliver();
            } else if event.token == TOKEN_SIGNAL {
                self.on_signal();
            } else {
                self.on_event(event);
            }
        }
        // The deadline queue is sorted (every connection waits the same number of seconds), so
        // only its front is ever looked at, and an idle server checks nothing at all.
        // Dropping a connection closes its socket, which also removes it from epoll.
        while let Some(conn) = self.conns.pop_expired(self.now) {
            drop(conn);
        }
        // The state becomes final when the clock passes the moment the last race closes, with no
        // request needed (docs/STATE-PROTOCOL.md, "The final state"). Loop 0 alone watches for it
        // (its timer, `timeout_ms`), and `close_if_due` republishes once even if it were called
        // from more threads. Once final, this is one atomic read and no clock reading.
        if self.index == 0 && !self.app.is_final() {
            self.app.close_if_due(date::now());
        }
        self.release_places();
        self.report();
        Ok(())
    }

    /// How long `epoll_wait` may sleep: until the earliest deadline, the end of the grace period
    /// or (loop 0 only, until the state is final) the final moment, whichever comes first, or for
    /// ever (-1) when there is none, so an idle server does not wake up at all. (A connection in
    /// Handling has no deadline, so during a shutdown only the end of the grace period bounds the
    /// wait.)
    fn timeout_ms(&self) -> i32 {
        let deadline = self.conns.next_deadline().map(|seconds| Duration::from_secs(seconds as u64));
        // The end of the grace period matters only while there is a connection to cut off. Loop
        // 0, waiting for the other loops after its own part is over, then sleeps until woken.
        let stop_at = if self.conns.len() > 0 { self.stop_at } else { None };
        // The final moment, in whole seconds of the server's clock (`date::now`), at most
        // FINAL_WAIT_SECS ahead. The clock counts whole seconds, so the loop wakes up to a second
        // after the moment; until then the rules have already closed and the pages keep asking,
        // which is the safe side.
        let final_due = if self.index == 0 && !self.app.is_final() {
            let secs = (self.app.final_at() - date::now()).clamp(0, FINAL_WAIT_SECS);
            Some(self.start.elapsed() + Duration::from_secs(secs as u64))
        } else {
            None
        };
        let Some(due) = [deadline, stop_at, final_due].into_iter().flatten().min() else { return -1 };
        let left = due.saturating_sub(self.start.elapsed());
        // At most FINAL_WAIT_SECS seconds, so it fits an i32. The extra millisecond makes up for
        // `as_millis` rounding down: waking a moment early would only mean sleeping again.
        left.as_millis() as i32 + 1
    }

    /// Whether `run` may return. A loop's own part is over when the shutdown has begun and either
    /// every connection is finished or the grace period has run out (a second signal ends it at
    /// once); whatever is still open is closed then. Loops 1 to n-1 then return and tell loop 0.
    /// Loop 0 returns only when all of them have: it holds the signalfd, and a second signal must
    /// still reach a loop that is waiting for a slow client.
    fn finished(&mut self) -> bool {
        if self.left.is_none() {
            let over = match self.stop_at {
                None => false,
                Some(stop_at) => self.conns.len() == 0 || self.start.elapsed() >= stop_at,
            };
            if !over {
                return false;
            }
            self.left = Some(self.conns.len());
            for token in self.conns.tokens() {
                self.conns.remove(token); // closes the socket
            }
            if self.index != 0 {
                self.shared.over.fetch_add(1, Ordering::Release);
                self.shared.mailboxes[0].waker().wake();
            }
        }
        self.index != 0 || self.shared.over.load(Ordering::Acquire) == self.shared.count() - 1
    }

    /// Loop 0's signalfd is readable: SIGINT or SIGTERM arrived. Reading the records (`drain`)
    /// makes it unreadable again, so level-triggered epoll does not report it for ever. The
    /// signal is counted where every loop can see it, and every other loop is woken through its
    /// mailbox to look (`follow_stop`), as this one does at once.
    fn on_signal(&mut self) {
        let Some(signals) = &self.signals else { return };
        if !signals.drain() {
            return; // nothing was there (cannot happen with level triggering, but costs nothing)
        }
        // Release: a loop that sees the new count also sees everything this loop did before.
        self.shared.signals.fetch_add(1, Ordering::Release);
        for (index, mailbox) in self.shared.mailboxes.iter().enumerate() {
            if index != self.index {
                mailbox.waker().wake();
            }
        }
        self.follow_stop();
    }

    /// Acts on the signals loop 0 has counted and this loop has not acted on yet: the first one
    /// begins the shutdown, a second one ends the grace period at once. One atomic load per
    /// round while serving.
    fn follow_stop(&mut self) {
        let seen = self.shared.signals.load(Ordering::Acquire);
        if seen == self.signals_seen {
            return;
        }
        if self.signals_seen == 0 {
            self.begin_shutdown();
        }
        if seen >= 2 {
            self.stop_at = Some(self.start.elapsed());
        }
        self.signals_seen = seen;
    }

    /// The shutdown, in the order a network service should take it: refuse new work, finish the
    /// work already accepted within a bound, then stop.
    /// 1. This loop stops watching the listening socket and drops its clone. When every loop has
    ///    done so the socket is closed, and the kernel refuses every new connection at once (and
    ///    resets those still in its queue that were never accepted), so a client learns straight
    ///    away to try again instead of waiting for an answer that will not come.
    /// 2. Every connection that has sent nothing is closed: nobody is waiting for an answer
    ///    there. Each gets one last read first, for a request that arrived in this very round.
    /// 3. Everything else (a request partly received, one with a helper thread, an answer being
    ///    written or drained) carries on as usual, for at most GRACE_SECS (`finished`).
    fn begin_shutdown(&mut self) {
        if let Some(listener) = self.listener.take() {
            // Removed first, then dropped: an EPOLLEXCLUSIVE entry can only be removed, and while
            // other loops still hold clones, dropping ours alone would not remove it.
            let _ = self.epoll.remove(listener.as_fd());
            drop(listener); // the last clone of all loops closes the listening socket
        }
        for token in self.conns.tokens() {
            if !self.silent(token) {
                continue;
            }
            // The last read: a request that is already in the socket's buffer is served (or kept,
            // if it is only partly there), as if epoll had reported it.
            self.on_event(sys::Event { token, readable: true, writable: false, failed: false });
            if self.silent(token) {
                self.conns.remove(token); // closes the socket: the client sees the end at once
            }
        }
        self.in_flight = self.conns.len();
        self.stop_at = Some(self.start.elapsed() + Duration::from_secs(GRACE_SECS));
    }

    /// A connection still waiting for the first byte of its request.
    fn silent(&mut self, token: u64) -> bool {
        matches!(self.conns.get(token), Some(conn) if conn.state == State::Reading && conn.input.is_empty())
    }

    /// The deadline of a connection that starts waiting now. `now` is rounded down to whole
    /// seconds, so one second is added: the connection gets between DEADLINE_SECS and
    /// DEADLINE_SECS + 1 seconds, never less than promised.
    fn deadline(&self) -> u32 {
        self.now + DEADLINE_SECS + 1
    }

    /// Takes up to ACCEPT_BATCH waiting connections and tries to serve each at once. Once the
    /// shutdown has dropped this loop's listener there is nothing to accept (an event for it from
    /// the same round is ignored). With several loops another loop may have taken the connection
    /// that woke this one: then the first `accept` says nobody is waiting, and that is all.
    fn accept_some(&mut self) {
        for _ in 0..ACCEPT_BATCH {
            let Some(listener) = &self.listener else { return };
            match sys::accept(listener) {
                Ok(None) => return, // nobody else is waiting
                Ok(Some((stream, peer))) => self.admit(stream, peer.ip()),
                Err(_) => {
                    // Out of descriptors (EMFILE) or kernel memory. The connection stays in the
                    // kernel's queue and the listener stays readable, so with level triggering
                    // the next `epoll_wait` would return at once and the loop would spin. Free a
                    // descriptor by closing the oldest connection that has not sent a request;
                    // if there is none, pause for 10 ms: the only sleep on this thread.
                    self.accept_failures += 1;
                    if self.conns.evict_oldest_reading().is_none() {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    return;
                }
            }
        }
    }

    /// A new connection: into the table, then served as far as it can go right now.
    fn admit(&mut self, stream: TcpStream, peer: IpAddr) {
        self.accepted += 1;
        // One client holds at most limit::PER_CLIENT connections of this loop (docs/HTTP.md,
        // "Open connections per client"); one more is closed at once (dropped here), with nothing
        // sent. Asked first, so a refused newcomer never makes room by evicting somebody else.
        // The trusted proxy is exempt: behind the tunnel every visitor arrives from it.
        let exempt = self.proxy.is_some_and(|proxy| proxy.to_canonical() == peer.to_canonical());
        let seat = if exempt { Some(0) } else { self.conns.enter(client::key(peer)) };
        let Some(seat) = seat else {
            self.crowded += 1;
            return;
        };
        // With every place taken, room is made by closing the oldest connection of this loop that
        // has not yet sent a whole request. If there is none, the new one is closed at once
        // (dropped here).
        if !self.take_place() {
            self.conns.leave(seat);
            self.refused += 1;
            return;
        }
        let token = self.conns.insert(stream, self.deadline(), seat);
        // Most clients send their request right behind the handshake, so it is usually here
        // already: read it now. A request answered by this call never touches epoll at all, and
        // the whole connection is accept, read, write, close. Otherwise the connection starts
        // being watched, for whatever its state now waits for.
        let Some(state) = self.advance_guarded(token, Some(peer)) else { return };
        let Some(conn) = self.conns.get(token) else { return };
        let added = self.epoll.add(conn.stream.as_fd(), interest(state), token).is_ok();
        if !added {
            self.conns.remove(token);
        }
    }

    /// Reserves one of the MAX_CONNS places that all loops share, for a connection about to be
    /// inserted. When every place is taken (by any loop), the oldest connection of this loop that
    /// has not yet sent a whole request is closed and its place used: whoever holds a slot without
    /// asking for anything loses it first. A loop touches only its own table, so with several
    /// loops "oldest" means the oldest of this loop. False when this loop has no such connection:
    /// the new one must be refused.
    ///
    /// The count is reserved before it is checked (`fetch_add`), so two loops that take the last
    /// place at the same moment cannot both get it. Relaxed is enough: the number guards nothing
    /// but itself.
    fn take_place(&mut self) -> bool {
        self.release_places();
        let before = self.shared.open.fetch_add(1, Ordering::Relaxed);
        self.counted += 1;
        if before < self.shared.max_conns {
            return true;
        }
        let evicted = self.conns.evict_oldest_reading().is_some();
        // One place too many is held either way: the evicted connection's, or the one just taken.
        self.shared.open.fetch_sub(1, Ordering::Relaxed);
        self.counted -= 1;
        evicted
    }

    /// Gives back the places of the connections this loop has closed since it last looked. Called
    /// before every reservation and once per round, so the shared count is never below the
    /// connections really open and is above it only by those closed in the current round.
    fn release_places(&mut self) {
        let open = self.conns.len();
        if self.counted > open {
            self.shared.open.fetch_sub(self.counted - open, Ordering::Relaxed);
            self.counted = open;
        }
    }

    /// A socket in the table is ready.
    fn on_event(&mut self, event: sys::Event) {
        let token = event.token;
        // A stale token: the connection was closed earlier in this round (evicted, or expired
        // and its slot reused). The generation in the token makes the lookup fail.
        let Some(conn) = self.conns.get(token) else { return };
        let before = conn.state;
        // An error or a hang-up is reported whatever the interest. While reading, the read below
        // sees it (0 or an error) and closes; in any other state nothing is left to do but close,
        // and leaving the socket open would make `epoll_wait` report it again at once, for ever.
        if event.failed && before != State::Reading {
            self.conns.remove(token);
            return;
        }
        let Some(after) = self.advance_guarded(token, None) else { return };
        if interest(after) != interest(before) {
            let Some(conn) = self.conns.get(token) else { return };
            let changed = self.epoll.modify(conn.stream.as_fd(), interest(after), token).is_ok();
            if !changed {
                self.conns.remove(token);
            }
        }
    }

    /// `advance` with the panic policy of the server (`helpers::stop_if_poisoned`): a panic costs
    /// its one connection, which gets the fixed 500 if nothing was sent to it yet; then, if the
    /// panic left a lock of the shared state poisoned, the server stops so that a restart replays
    /// the journal. Without this catch a panic would end the loop's thread, and with it the server.
    fn advance_guarded(&mut self, token: u64, peer: Option<IpAddr>) -> Option<State> {
        match panic::catch_unwind(AssertUnwindSafe(|| self.advance(token, peer))) {
            Ok(next) => next,
            Err(_) => {
                self.panics += 1;
                if let Some(conn) = self.conns.remove(token) {
                    if conn.state == State::Reading {
                        // One try: 52 bytes always fit an empty send buffer.
                        let _ = (&conn.stream).write(errors::for_status(500));
                    }
                }
                helpers::stop_if_poisoned(self.app.poisoned());
                None
            }
        }
    }

    /// Takes every step the connection can take now without waiting. Returns the state it now
    /// waits in, or None when it is finished: then it has been removed and its socket closed.
    /// `peer` is the client's address when the connection was accepted in this same call.
    fn advance(&mut self, token: u64, peer: Option<IpAddr>) -> Option<State> {
        let state = self.conns.get(token)?.state;
        let next = match state {
            State::Reading => self.read_request(token, peer),
            State::Writing => self.write_rest(token),
            State::Draining => self.drain(token),
            // A helper thread holds the request; nothing to do until its answer comes (`deliver`).
            State::Handling => Some(State::Handling),
        };
        if next.is_none() {
            self.conns.remove(token); // dropping the connection closes the socket
        }
        next
    }

    /// Reading: one read, then the parser decides. Level-triggered, so one read per wake-up is
    /// enough: if more is waiting, the next `epoll_wait` says so again.
    fn read_request(&mut self, token: u64, peer: Option<IpAddr>) -> Option<State> {
        let conn = self.conns.get(token)?;
        // `parse` answers Incomplete only while fewer than REQUEST_BUFFER bytes have arrived
        // (src/request.rs), so `room` is never 0 and a read of 0 bytes always means "closed".
        let room = request::REQUEST_BUFFER - conn.input.len();
        let n = match (&conn.stream).read(&mut self.scratch[..room]) {
            Ok(0) => return None, // the client closed before finishing its request
            Ok(n) => n,
            // Nothing yet (a connection tried right after accept), or a signal: wait for epoll.
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {
                return Some(State::Reading);
            }
            Err(_) => return None, // reset by the client
        };

        // A short read is the normal case for a request in pieces: the bytes so far are kept in
        // `conn.input` and the parser runs again over all of them. Re-parsing from the start is
        // deliberate: one pass over at most 6 KB per packet, and the deadline bounds the packets.
        let pieces = !conn.input.is_empty();
        if pieces {
            conn.input.extend_from_slice(&self.scratch[..n]);
        }
        let parsed = if pieces { request::parse(&conn.input) } else { request::parse(&self.scratch[..n]) };

        match parsed {
            Parsed::Incomplete => {
                // The first piece of a request that did not arrive whole. This copy is the only
                // allocation on the loop, and only for such a request. The deadline stays.
                if !pieces {
                    conn.input = self.scratch[..n].to_vec();
                }
                Some(State::Reading)
            }
            Parsed::Invalid(status) => {
                let reply = errors::for_status(status);
                match write_some(&conn.stream, reply, &mut conn.sent) {
                    Ok(Progress::Done) => {
                        // The client may still be sending (a 13 KB header, a huge body). Closing a
                        // socket with unread input makes the kernel send a reset, which can
                        // destroy our answer on its way. So: tell the client we are done sending
                        // (FIN after the answer), then read and discard until it closes or the
                        // deadline passes.
                        let _ = conn.stream.shutdown(Shutdown::Write);
                        conn.input = Vec::new();
                        conn.state = State::Draining;
                        let deadline = self.deadline();
                        self.conns.rearm(token, deadline);
                        Some(State::Draining)
                    }
                    // Practically impossible for an answer of about 50 bytes. It is sent like any
                    // other answer then, and the connection closes without draining.
                    Ok(Progress::Blocked) => {
                        conn.output = Output::Static(reply);
                        conn.input = Vec::new();
                        conn.state = State::Writing;
                        let deadline = self.deadline();
                        self.conns.rearm(token, deadline);
                        Some(State::Writing)
                    }
                    Err(_) => None,
                }
            }
            Parsed::Complete(req) => {
                // Who is asking (src/client.rs). Right after accept the address is known; later it
                // costs one `getpeername`, only for a request that did not arrive at once. If the
                // client is already gone, the address does not matter.
                let ip = match peer {
                    Some(ip) => ip,
                    None => conn.stream.peer_addr().map(|a| a.ip()).unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED)),
                };
                let key = client::key(client::address(&req, ip, self.proxy));
                // The rate limits (src/limit.rs), before any answer is chosen, so the page and the
                // state count too. A read asks this loop's own table: no lock, no allocation, no
                // system call. A POST asks the tables all loops share, under one short lock; it
                // goes on to a helper anyway, which costs far more. Refused: the fixed 429.
                let class = Class::of(&req);
                let allowed = match (class, self.reads.as_mut()) {
                    (Class::Read, Some(reads)) => reads.take(key, limit::READ, 1, self.now_ms),
                    (Class::Read, None) => true,
                    _ => limit::allow(key, class),
                };
                if !allowed {
                    self.limited += 1;
                    return self.start_writing(token, Output::Static(errors::rate_limited(class)));
                }

                // The answer: a prepared one first (shared bytes, never copied), else one built in
                // `out`.
                let set = self.reader.current(&self.app.published);
                let hot = http::answer_prepared(&req, set);
                // An answer that can wait (the disk, a password hash, a lock held across an
                // fsync) is built by a helper thread, which gets its own copy of the request.
                // Prepared answers never come here: they stay a few microseconds on this thread.
                if hot.is_none() && router::needs_helper(&req) {
                    let request = if pieces { std::mem::take(&mut conn.input) } else { self.scratch[..n].to_vec() };
                    return self.hand_off(token, request, key);
                }
                let bytes: &[u8] = match &hot {
                    Some(hot) => hot.bytes(),
                    None => {
                        http::answer_dynamic(&req, &self.app, set, &mut self.out);
                        &self.out
                    }
                };

                // The first write is tried at once, without waiting for "writable": a new
                // connection's send buffer is empty, and on this kernel the first write took
                // 110,048 B over a network and 2.6 MB on loopback, so nearly every answer
                // leaves in this one call.
                let mut sent = 0;
                let progress = write_some(&conn.stream, bytes, &mut sent);
                let next = match progress {
                    Ok(Progress::Done) => None, // answered: close
                    Ok(Progress::Blocked) => {
                        // The rest must outlive this function. A prepared answer is shared by
                        // copying a pointer; anything else (a built answer, the head of a HEAD
                        // answer) is copied once.
                        conn.output = match hot {
                            Some(hot) if hot.len == hot.wire.bytes().len() => Output::Shared(hot.wire.shared()),
                            _ => Output::Owned(bytes.into()),
                        };
                        conn.sent = sent;
                        conn.input = Vec::new();
                        conn.state = State::Writing;
                        Some(State::Writing)
                    }
                    Err(_) => None, // the client is gone
                };
                // One larger answer (a long list) gives its memory back instead of pinning it.
                if self.out.capacity() > OUT_KEEP {
                    self.out = Vec::new();
                }
                if next.is_some() {
                    let deadline = self.deadline();
                    self.conns.rearm(token, deadline);
                }
                next
            }
        }
    }

    /// Gives a complete request to a helper thread. Until its answer comes back (`deliver`), the
    /// connection waits in state Handling: no deadline, because how long the disk or a hash takes
    /// is not the client's fault, and watched for nothing, because a level-triggered "readable"
    /// left on would wake the loop at once, for ever, for a client that sends more or closes. An
    /// error or a hang-up is still reported, and closes the connection (`on_event`).
    fn hand_off(&mut self, token: u64, request: Vec<u8>, client: u64) -> Option<State> {
        let job = Job { token, request, client, reply_to: Arc::clone(&self.mailbox) };
        if self.helpers.submit(job).is_err() {
            // QUEUE requests already wait for the helpers. Rather than queue without end, this
            // client hears at once to try again in a second.
            self.busy += 1;
            return self.start_writing(token, Output::Static(helpers::busy()));
        }
        self.conns.get(token)?.state = State::Handling;
        self.conns.disarm(token);
        Some(State::Handling)
    }

    /// The mailbox's eventfd is readable: helpers have finished answers. Each one goes to its
    /// connection. If the client left meanwhile, its connection was closed and the token now finds
    /// nothing (the slot's generation moved on, even if a new connection lives in it): the answer
    /// is dropped. What the request changed stays changed; a registration answered 201 is on disk.
    fn deliver(&mut self) {
        let mut finished = std::mem::take(&mut self.finished);
        self.mailbox.take_all(&mut finished);
        for (token, output) in finished.drain(..) {
            let handling = matches!(self.conns.get(token), Some(conn) if conn.state == State::Handling);
            if !handling {
                continue;
            }
            match self.start_writing(token, output) {
                None => {
                    self.conns.remove(token); // all sent, or the client is gone: close
                }
                Some(state) => {
                    let Some(conn) = self.conns.get(token) else { continue };
                    if self.epoll.modify(conn.stream.as_fd(), interest(state), token).is_err() {
                        self.conns.remove(token);
                    }
                }
            }
        }
        self.finished = finished; // empty again, with its memory kept for the next round
    }

    /// The first write of an answer that is not prepared: a helper's, or the 503 of a full queue.
    /// None when it is all sent or the client is gone (the caller closes); otherwise the rest is
    /// kept and the connection waits in Writing, with a deadline, as after an inline answer.
    fn start_writing(&mut self, token: u64, output: Output) -> Option<State> {
        let deadline = self.deadline();
        let conn = self.conns.get(token)?;
        let mut sent = 0;
        match write_some(&conn.stream, output.bytes(), &mut sent) {
            Ok(Progress::Done) | Err(_) => None,
            Ok(Progress::Blocked) => {
                conn.output = output;
                conn.sent = sent;
                conn.state = State::Writing;
                self.conns.rearm(token, deadline);
                Some(State::Writing)
            }
        }
    }

    /// Writing: the client's receive window has room again. Each write it accepts gives it
    /// another DEADLINE_SECS; a client that accepts nothing is closed when they run out.
    fn write_rest(&mut self, token: u64) -> Option<State> {
        let conn = self.conns.get(token)?;
        let before = conn.sent;
        match write_some(&conn.stream, conn.output.bytes(), &mut conn.sent) {
            Ok(Progress::Done) => None,
            Ok(Progress::Blocked) => {
                if conn.sent != before {
                    let deadline = self.deadline();
                    self.conns.rearm(token, deadline);
                }
                Some(State::Writing)
            }
            Err(_) => None,
        }
    }

    /// Draining: the answer is sent and our side is shut down; whatever still comes is read and
    /// thrown away until the client closes. The deadline set on entering bounds it.
    fn drain(&mut self, token: u64) -> Option<State> {
        let conn = self.conns.get(token)?;
        match (&conn.stream).read(&mut self.scratch[..]) {
            Ok(0) => None,
            Ok(_) => Some(State::Draining),
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => Some(State::Draining),
            Err(_) => None,
        }
    }

    /// One line on standard error, at most once per second, and only when something happened.
    fn report(&mut self) {
        if self.now == self.reported_at {
            return;
        }
        if self.index == 0 {
            self.changes_limited += limit::take_refused_changes();
        }
        let trouble = self.accept_failures + self.refused + self.crowded + self.panics + self.busy;
        if trouble + self.limited + self.changes_limited == 0 {
            return;
        }
        eprintln!(
            "event loop: {} failed accepts, {} connections refused with a full table, {} over the cap per client, {} handler panics, {} answered busy with a full helper queue, {} requests and {} changes refused by the rate limits",
            self.accept_failures, self.refused, self.crowded, self.panics, self.busy, self.limited, self.changes_limited
        );
        self.accept_failures = 0;
        self.refused = 0;
        self.crowded = 0;
        self.panics = 0;
        self.busy = 0;
        self.limited = 0;
        self.changes_limited = 0;
        self.reported_at = self.now;
    }
}

/// What a connection in `state` is watched for. Level-triggered epoll repeats a ready event until
/// it is dealt with, so the interest must be exactly what the state waits for: "readable" while
/// reading or draining, "writable" while writing, nothing while a helper thread holds it.
fn interest(state: State) -> u32 {
    match state {
        State::Reading | State::Draining => sys::READABLE,
        State::Writing => sys::WRITABLE,
        State::Handling => 0,
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Progress {
    /// Every byte is with the kernel.
    Done,
    /// The kernel's send buffer is full; wait for "writable" and call again.
    Blocked,
}

/// Writes as much of `bytes[*sent..]` as the kernel takes right now and advances `sent`.
///
/// A short write is normal on a non-blocking socket: the kernel took what fitted, so the loop
/// tries the rest at once, and only `WouldBlock` (no room at all) means waiting. `std` ignores
/// SIGPIPE and sends with MSG_NOSIGNAL, so a client that vanished is an ordinary error.
fn write_some(stream: &TcpStream, bytes: &[u8], sent: &mut u32) -> io::Result<Progress> {
    while (*sent as usize) < bytes.len() {
        match (&*stream).write(&bytes[*sent as usize..]) {
            Ok(0) => return Err(io::Error::from(ErrorKind::WriteZero)),
            // Answers are at most a few hundred kilobytes, so the count fits a u32.
            Ok(n) => *sent += n as u32,
            Err(e) if e.kind() == ErrorKind::WouldBlock => return Ok(Progress::Blocked),
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(Progress::Done)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alloc_count::snapshot;

    fn pair() -> (TcpStream, TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap(); // a free port on loopback
        let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (server, _) = listener.accept().unwrap();
        server.set_nonblocking(true).unwrap();
        (server, client)
    }

    #[test]
    fn write_some_done_in_one_call_for_a_small_reply() {
        let (server, mut client) = pair();
        let reply = errors::for_status(431);
        let mut sent = 0;
        assert_eq!(write_some(&server, reply, &mut sent).unwrap(), Progress::Done);
        assert_eq!(sent as usize, reply.len());
        drop(server);
        let mut got = Vec::new();
        client.read_to_end(&mut got).unwrap();
        assert_eq!(got, reply);
    }

    /// 16 MB is far more than the kernel buffers of a connection whose reader does nothing, so the
    /// first call must stop with Blocked. Then the reader starts, the writer waits for WRITABLE
    /// through epoll as the loop does, and every byte must arrive in order.
    #[test]
    fn write_some_reports_blocked_and_resumes() {
        let (server, client) = pair();
        let body: Arc<[u8]> = (0..16 * 1024 * 1024).map(|i| (i % 251) as u8).collect::<Vec<u8>>().into();
        let mut sent = 0;
        assert_eq!(write_some(&server, &body, &mut sent).unwrap(), Progress::Blocked);
        assert!(sent > 0 && (sent as usize) < body.len(), "sent {}", sent);

        let reader = std::thread::spawn(move || {
            let mut client = client;
            let mut got = Vec::new();
            client.read_to_end(&mut got).unwrap();
            got
        });
        let mut epoll = sys::Epoll::new().unwrap();
        epoll.add(server.as_fd(), sys::WRITABLE, 1).unwrap();
        let mut waits = 0;
        loop {
            match write_some(&server, &body, &mut sent).unwrap() {
                Progress::Done => break,
                Progress::Blocked => {
                    assert_eq!(epoll.wait(5000).unwrap(), 1, "no WRITABLE within 5 s");
                    assert!(epoll.event(0).writable);
                    waits += 1;
                }
            }
        }
        assert!(waits > 0);
        drop(server);
        let got = reader.join().unwrap();
        assert_eq!(got.len(), body.len());
        assert!(got[..] == body[..], "the bytes differ");
    }

    /// The whole loop, socket included: `turn` accepts, reads, answers, writes and closes. A
    /// prepared answer must allocate nothing there either, the connection table, the rate limit
    /// and the count per client included (the test switches the loop's read limit and gate on). The first round warms up
    /// the table (its slot vector and free list grow once). Then the same for a refused read:
    /// the fixed 429, also without an allocation.
    #[test]
    fn a_prepared_answer_on_the_loop_allocates_nothing() {
        let dir = std::env::temp_dir().join(format!("d2-loop-{}-alloc", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        crate::crypto::init().unwrap(); // a new journal's id is random; every Linux has /dev/urandom
        let app = Arc::new(App::open(dir.to_str().unwrap()).unwrap()); // temp_dir is valid UTF-8 here
        // No request of this test reaches a helper; one is started because the loop needs them.
        let handle: helpers::Handle = Arc::new(|_: &[u8], _: u64| Output::Static(errors::for_status(500)));
        let helpers = Arc::new(Helpers::start(1, handle, Arc::new(|| false)));
        let listener = Arc::new(TcpListener::bind("127.0.0.1:0").unwrap());
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap();
        // Blocks SIGTERM for this test thread only; no signal is sent here.
        let signals = sys::watch_signals(&[sys::SIGTERM]).unwrap();
        let shared = Arc::new(Loops::new(1, 16).unwrap());
        let mut server = Loop::new(0, listener, Some(signals), app, helpers, shared).unwrap();
        // `limit::init` is never called in tests, so the loop came without a read table or a
        // connection gate: both are switched on here, so their cost is counted too.
        server.reads = Some(Box::new(limit::Table::new()));
        server.conns.set_gate(Some(Box::new(limit::Gate::new())));

        let state = &b"GET /api/state HTTP/1.1\r\nHost: x\r\n\r\n"[..];
        for (name, request, status) in [
            ("loop-state-200", state, &b"HTTP/1.1 200 "[..]),
            ("loop-page-200", &b"GET / HTTP/1.1\r\nHost: x\r\nAccept-Encoding: gzip\r\n\r\n"[..], &b"HTTP/1.1 200 "[..]),
            ("loop-state-429", state, &b"HTTP/1.1 429 "[..]),
        ] {
            if status.starts_with(b"HTTP/1.1 429") {
                // Empty this client's bucket at a moment far ahead of the loop's clock: no time
                // that the loop sees can refill it, however slow the test runs.
                let key = client::key(IpAddr::V4(Ipv4Addr::LOCALHOST));
                let reads = server.reads.as_mut().unwrap(); // set above
                while reads.take(key, limit::READ, 1, u64::MAX / 2) {}
            }
            let mut counts = (0, 0);
            for _round in 0..2 {
                let mut client = TcpStream::connect(addr).unwrap();
                client.write_all(request).unwrap();
                let before = snapshot();
                // The connection is in the listen queue, so the first turn returns at once. If
                // the request was not there yet at accept, later turns read it.
                server.turn().unwrap();
                while server.conns.len() > 0 {
                    server.turn().unwrap();
                }
                let after = snapshot();
                counts = (after.0 - before.0, after.1 - before.1);
                let mut response = Vec::new();
                client.read_to_end(&mut response).unwrap();
                assert!(response.starts_with(status), "{}", String::from_utf8_lossy(&response));
            }
            println!("alloc request={} allocs={} bytes={}", name, counts.0, counts.1);
            assert_eq!(counts.0, 0, "{} allocated on the loop", name);
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}
