//! Rate limiting: token buckets in tables of fixed size (docs/HTTP.md, "Rate limits").
//!
//! A token bucket allows short bursts but bounds the long-term rate. It holds at most `burst`
//! tokens, tokens drip in at a fixed rate, and every request spends one. When the bucket is
//! empty the request is refused with a fixed 429 (`errors::rate_limited`).
//!
//! Every client has three buckets, one per `Class` of request, each in a table of its own:
//!
//! - Read (every request that is not a POST): 240 in a burst, then 20 per second. Each event loop
//!   keeps its own table (`Loop::reads` in src/event_loop.rs), so the hot path takes no lock.
//! - Write (a POST that may reach the disk or the state lock): 40, then 1 every 4 s.
//! - Login (a POST that hashes a password: log-in and sign-up): 20, then 1 every 10 s.
//!
//! The Write and Login tables are shared by all loops, behind the one mutex `LIMITS`, together
//! with one bucket for the whole server: accepted changes (each one a journal write with
//! `fdatasync`), 210 in a burst, then 1 every 5 s, however many addresses send them.
//!
//! A table is built like a 4-way set-associative CPU cache: 512 rows of 4 slots, 48 KB however
//! many clients appear. A client's key picks its row; when the row is full we forget the client
//! that has nothing worth remembering (its bucket full again), or else the one seen least
//! recently. A forgotten client simply starts again with a full bucket, so the table fails open:
//! whoever fills it can never cause an innocent client to be refused.
//!
//! Time is a parameter of every method of `Table`, `Bucket` and `Limits` (`now_ms`, milliseconds),
//! so the unit tests run any number of seconds in an instant. Only `now_ms()` below reads the
//! clock (`Instant`, which Linux answers in user space through the vDSO: no system call). Nothing
//! here allocates, except the tables each loop makes at start-up (`reads_table`, `gate`).
//!
//! The same file holds the cap on open connections per client (`Gate`, docs/HTTP.md "Open
//! connections per client"): not a bucket but a count, one up when a loop accepts a connection
//! and one down when it closes it.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Instant;

use crate::request::{Method, Request};

pub const ROWS: usize = 512;
pub const WAYS: usize = 4;
/// Levels are kept in millionths of a token, so that a slow rate such as one token every
/// 4 seconds is still a whole number per millisecond (250). With whole tokens and a shared
/// timestamp, a client touching its slot every second would reset the clock each time and
/// never earn a write token back.
pub const TOKEN: u64 = 1_000_000;

/// How a bucket behaves: `burst` whole tokens at most, `per_ms` millionths of a token gained
/// per millisecond. `burst * TOKEN` must fit in a `u32`, so `burst` is at most 4,294.
#[derive(Clone, Copy)]
pub struct Rate {
    pub burst: u32,
    pub per_ms: u32,
}

/// Per client, reads: 240 in a burst, then 20 per second. One browser makes at most 3 requests
/// when it opens the page and 4 a minute after; 20/s keeps 300 polling browsers behind one
/// shared address (a school's NAT) alive, and the burst lets 80 of them open the page at once.
pub const READ: Rate = Rate { burst: 240, per_ms: 20_000 };
/// Per client, writes: 40 in a burst, then 1 every 4 s. A classroom of 30 behind one address can
/// register at once; a guesser gets 10 wrong answers (each costs 1 + PENALTY), then 3.75 a minute.
pub const WRITE: Rate = Rate { burst: 40, per_ms: 250 };
/// Per client, password hashes (log-in, sign-up): 20 in a burst, then 1 every 10 s. One hash is
/// about half a second of one of the two helper threads; one address can then keep a helper
/// busy for at most 5 % of the time once its burst is spent.
pub const LOGIN: Rate = Rate { burst: 20, per_ms: 100 };
/// The whole server: accepted changes, 210 in a burst (every place taken twice over), then 1
/// every 5 s: at most 17,280 journal records a day, however many addresses send them.
pub const CHANGES: Rate = Rate { burst: 210, per_ms: 200 };
/// What a failed guess costs on top of its own token: a POST answered 403 (a wrong name, code or
/// password) or a lookup that finds nothing. Four tokens per wrong answer turn the roughly 15,000
/// candidate JMBGs of one known birthday into days per address instead of seconds.
pub const PENALTY: u32 = 3;

/// The kinds of request a client makes, each with its own bucket.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Class {
    Read,
    Write,
    Login,
}

impl Class {
    /// Every POST is a Write, except the two that hash a password; everything else is a Read,
    /// a wrong method and an unknown path included. Decided from the method and the path alone,
    /// before anything else is looked at.
    pub fn of(req: &Request) -> Class {
        match (req.method, req.path) {
            (Method::Post, "/api/account/login" | "/api/account/register") => Class::Login,
            (Method::Post, _) => Class::Write,
            _ => Class::Read,
        }
    }

    pub fn rate(self) -> Rate {
        match self {
            Class::Read => READ,
            Class::Write => WRITE,
            Class::Login => LOGIN,
        }
    }
}

/// The `Retry-After` of a refusal: the seconds until one token is back, rounded up.
pub fn retry_secs(rate: Rate) -> u64 {
    (TOKEN / rate.per_ms as u64).div_ceil(1000)
}

/// min(burst, level + elapsed * per_ms), in u64 arithmetic, saturating.
fn refill(level: u32, rate: Rate, elapsed_ms: u64) -> u32 {
    let cap = rate.burst as u64 * TOKEN;
    let gained = elapsed_ms.saturating_mul(rate.per_ms as u64);
    let level = (level as u64).saturating_add(gained);
    // The result is at most `cap`, which fits in u32 (see `Rate`).
    if level > cap { cap as u32 } else { level as u32 }
}

fn full(rate: Rate) -> u32 {
    (rate.burst as u64 * TOKEN) as u32 // fits, see `Rate`
}

/// One remembered client: 8 + 8 + 4 bytes, padded to 24.
#[derive(Clone, Copy)]
struct Slot {
    /// The client's key; 0 marks an empty slot.
    key: u64,
    /// When the level was last brought up to date.
    last_ms: u64,
    /// Millionths of a token.
    level: u32,
}

const EMPTY: Slot = Slot { key: 0, last_ms: 0, level: 0 };

impl Slot {
    fn refill(&mut self, rate: Rate, now_ms: u64) {
        self.level = refill(self.level, rate, now_ms.saturating_sub(self.last_ms));
        self.last_ms = now_ms;
    }

    /// True if, at `now_ms`, the bucket would be full: forgetting this client loses nothing.
    fn idle(&self, rate: Rate, now_ms: u64) -> bool {
        refill(self.level, rate, now_ms.saturating_sub(self.last_ms)) == full(rate)
    }
}

/// One bucket per client for one `Class`. The rate is not stored but passed to every call, so a
/// new table is all zeros: as a `static` it costs no byte in the executable, and its pages become
/// resident only when touched.
pub struct Table {
    /// Random at start-up, so nobody can choose keys that all land in one row.
    salt: u64,
    slots: [Slot; ROWS * WAYS],
}

impl Table {
    /// Do not build one on a thread's stack outside tests (48 KB): see `reads_table`.
    pub const fn new() -> Table {
        Table { salt: 0, slots: [EMPTY; ROWS * WAYS] }
    }

    pub fn set_salt(&mut self, salt: u64) {
        self.salt = salt;
    }

    /// Index of the first slot of the key's row: the top 9 bits of the mixed key (2^9 = ROWS).
    fn row(&self, key: u64) -> usize {
        ((((key ^ self.salt).wrapping_mul(MIX)) >> 55) as usize) * WAYS
    }

    /// Index of the key's slot, if it is remembered.
    fn find(&self, key: u64) -> Option<usize> {
        let first = self.row(key);
        (first..first + WAYS).find(|&i| self.slots[i].key == key)
    }

    /// Spends `tokens` for `key`. Returns false, and spends nothing, if there are not enough.
    pub fn take(&mut self, key: u64, rate: Rate, tokens: u32, now_ms: u64) -> bool {
        // Key 0 marks an empty slot, so a real key 0 is folded onto key 1.
        let key = key.max(1);
        let i = match self.find(key) {
            Some(i) => {
                self.slots[i].refill(rate, now_ms);
                i
            }
            None => {
                let i = self.victim(key, rate, now_ms);
                self.slots[i] = Slot { key, last_ms: now_ms, level: full(rate) };
                i
            }
        };
        let level = &mut self.slots[i].level;
        let cost = tokens as u64 * TOKEN;
        if (*level as u64) < cost {
            return false;
        }
        // cost <= level <= u32::MAX, so the cast is exact.
        *level -= cost as u32;
        true
    }

    /// Chooses the slot a new key replaces in its row: an empty one; else one whose bucket
    /// would be full (nothing to remember); else the one seen least recently.
    fn victim(&self, key: u64, rate: Rate, now_ms: u64) -> usize {
        let first = self.row(key);
        let row = first..first + WAYS;
        if let Some(i) = row.clone().find(|&i| self.slots[i].key == 0) {
            return i;
        }
        if let Some(i) = row.clone().find(|&i| self.slots[i].idle(rate, now_ms)) {
            return i;
        }
        let mut oldest = first;
        for i in row {
            if self.slots[i].last_ms < self.slots[oldest].last_ms {
                oldest = i;
            }
        }
        oldest
    }

    /// Takes away up to `tokens` from a remembered key, never going below zero. Used to make a
    /// failed guess cost more. An unknown key is left alone.
    pub fn charge(&mut self, key: u64, rate: Rate, tokens: u32, now_ms: u64) {
        let key = key.max(1);
        if let Some(i) = self.find(key) {
            // Refill first: subtracting from a stale full level would be undone by the cap.
            self.slots[i].refill(rate, now_ms);
            let level = &mut self.slots[i].level;
            let cost = (tokens as u64 * TOKEN).min(*level as u64);
            *level -= cost as u32;
        }
    }
}

/// Odd 64-bit constant (2^64 divided by the golden ratio). Multiplying by it mixes every bit of
/// the key into the top bits, which pick the row.
const MIX: u64 = 0x9E37_79B9_7F4A_7C15;

/// One bucket with the same refill rule as the table, for the limit on the whole server.
pub struct Bucket {
    level: u32,
    last_ms: u64,
}

impl Bucket {
    /// All zeros, so it can be a `static`; call `fill` at start-up.
    pub const fn empty() -> Bucket {
        Bucket { level: 0, last_ms: 0 }
    }

    pub fn fill(&mut self, rate: Rate, now_ms: u64) {
        self.level = full(rate);
        self.last_ms = now_ms;
    }

    pub fn take(&mut self, rate: Rate, tokens: u32, now_ms: u64) -> bool {
        self.level = refill(self.level, rate, now_ms.saturating_sub(self.last_ms));
        self.last_ms = now_ms;
        let cost = tokens as u64 * TOKEN;
        if (self.level as u64) < cost {
            return false;
        }
        self.level -= cost as u32;
        true
    }
}

/// What all loops and helpers share: the Write and Login tables and the bucket of changes.
pub struct Limits {
    writes: Table,
    logins: Table,
    changes: Bucket,
}

impl Limits {
    /// All zeros (no salt, an empty bucket of changes), so `LIMITS` lives in `.bss`; `start`
    /// gives it its salt and fills the bucket.
    pub const fn new() -> Limits {
        Limits { writes: Table::new(), logins: Table::new(), changes: Bucket::empty() }
    }

    pub fn start(&mut self, salt: u64, now_ms: u64) {
        self.writes.set_salt(salt);
        self.logins.set_salt(salt);
        self.changes.fill(CHANGES, now_ms);
    }

    /// The table of a class. Reads have no table here: each loop keeps its own.
    fn table(&mut self, class: Class) -> Option<&mut Table> {
        match class {
            Class::Read => None,
            Class::Write => Some(&mut self.writes),
            Class::Login => Some(&mut self.logins),
        }
    }

    pub fn allow(&mut self, key: u64, class: Class, now_ms: u64) -> bool {
        match self.table(class) {
            Some(table) => table.take(key, class.rate(), 1, now_ms),
            None => true,
        }
    }

    pub fn penalise(&mut self, key: u64, class: Class, now_ms: u64) {
        if let Some(table) = self.table(class) {
            table.charge(key, class.rate(), PENALTY, now_ms);
        }
    }

    pub fn allow_change(&mut self, now_ms: u64) -> bool {
        self.changes.take(CHANGES, 1, now_ms)
    }
}

// ---------------------------------------------------------------------------------------------
// Open connections per client
// ---------------------------------------------------------------------------------------------

/// The most connections one client may hold open at once in one event loop. A browser opens at
/// most 6 to one host, and this server answers one request per connection and closes, so a
/// browser's connections live for milliseconds; 64 leaves room for ten browsers behind one address
/// opening the page in the same instant, and many more behind a NAT whose requests come one after
/// another. A client that only holds silent connections gets 64 of the 16,384 places.
pub const PER_CLIENT: u32 = 64;
/// Rows of the gate: 256 rows of 4 seats, 16 B a seat, 16 KB.
pub const GATE_ROWS: usize = 256;

/// One client that holds connections open: 8 + 4 bytes, padded to 16. A seat with `open == 0` is
/// free, whatever its key still says.
#[derive(Clone, Copy)]
struct Seat {
    key: u64,
    open: u32,
}

/// The open connections of the clients of one event loop. Built like `Table` (rows of 4, a salted
/// row function), but nothing needs forgetting: a seat is free again the moment its client's last
/// connection closes. A client whose row is full of other clients that hold connections is
/// admitted without being counted, so the gate fails open, like the buckets.
pub struct Gate {
    salt: u64,
    seats: [Seat; GATE_ROWS * WAYS],
}

impl Gate {
    pub const fn new() -> Gate {
        Gate { salt: 0, seats: [Seat { key: 0, open: 0 }; GATE_ROWS * WAYS] }
    }

    pub fn set_salt(&mut self, salt: u64) {
        self.salt = salt;
    }

    /// Index of the first seat of the key's row: the top 8 bits of the mixed key (2^8 = GATE_ROWS).
    fn row(&self, key: u64) -> usize {
        ((((key ^ self.salt).wrapping_mul(MIX)) >> 56) as usize) * WAYS
    }

    /// One more connection of `key`. None: refused, the client already holds PER_CLIENT. Else
    /// the number to give back to `leave` when the connection closes: the seat's index plus one,
    /// or 0 when the connection is not counted (its row is full).
    pub fn enter(&mut self, key: u64) -> Option<u32> {
        let first = self.row(key);
        let mut free = None;
        for i in first..first + WAYS {
            let seat = &mut self.seats[i];
            if seat.open > 0 && seat.key == key {
                if seat.open >= PER_CLIENT {
                    return None;
                }
                seat.open += 1;
                return Some(i as u32 + 1);
            }
            if seat.open == 0 && free.is_none() {
                free = Some(i);
            }
        }
        let Some(i) = free else { return Some(0) };
        self.seats[i] = Seat { key, open: 1 };
        Some(i as u32 + 1)
    }

    /// A connection that `enter` admitted is closed. Never below zero.
    pub fn leave(&mut self, seat: u32) {
        if let Some(seat) = (seat as usize).checked_sub(1).and_then(|i| self.seats.get_mut(i)) {
            seat.open = seat.open.saturating_sub(1);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// The process-wide limits
// ---------------------------------------------------------------------------------------------

static LIMITS: Mutex<Limits> = Mutex::new(Limits::new());
/// False until `init` says otherwise, so a process that never calls it (a unit test, the
/// allocation tests) is never limited. `LIMITS=off` keeps it false in the server.
static ON: AtomicBool = AtomicBool::new(false);
static SALT: AtomicU64 = AtomicU64::new(0);
static START: OnceLock<Instant> = OnceLock::new();
/// Changes refused since the last report (`take_refused_changes`): counted, never printed one
/// by one, so a flood does not become a flood of lines.
static REFUSED_CHANGES: AtomicU64 = AtomicU64::new(0);

/// The lock of `LIMITS`. Nothing panics while it is held (arithmetic on integers), but if
/// something ever did, the tables would still be whole numbers: the worst case is one bucket a
/// token off. So a poisoned lock is simply taken over instead of taking every request down.
fn lock() -> MutexGuard<'static, Limits> {
    LIMITS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Milliseconds since `init` (or since the first call).
pub fn now_ms() -> u64 {
    START.get_or_init(Instant::now).elapsed().as_millis() as u64
}

/// Called once by `main`, before the loops start: the random salt of every table, and whether
/// the limits apply at all (`LIMITS=off` for benchmarks and for `test/fill.py`).
pub fn init(salt: u64, on: bool) {
    let now = now_ms();
    SALT.store(salt, Ordering::Relaxed);
    lock().start(salt, now);
    ON.store(on, Ordering::Relaxed);
}

pub fn on() -> bool {
    ON.load(Ordering::Relaxed)
}

/// The Read table of one event loop, or None when the limits are off. Made once, when the loop
/// starts, on the heap: `Box::new` of 48 KB of zeros is the loop's only allocation for the limits.
pub fn reads_table() -> Option<Box<Table>> {
    if !on() {
        return None;
    }
    let mut table = Box::new(Table::new());
    table.set_salt(SALT.load(Ordering::Relaxed));
    Some(table)
}

/// The connection gate of one event loop, or None when the limits are off. Made once, when the
/// loop starts, like `reads_table`: 16 KB of zeros on the heap.
pub fn gate() -> Option<Box<Gate>> {
    if !on() {
        return None;
    }
    let mut gate = Box::new(Gate::new());
    gate.set_salt(SALT.load(Ordering::Relaxed));
    Some(gate)
}

/// A Write or a Login of `key`: one lock of `LIMITS`. A Read is always allowed here; the loop
/// asks its own table for those.
pub fn allow(key: u64, class: Class) -> bool {
    if !on() || class == Class::Read {
        return true;
    }
    let now = now_ms();
    lock().allow(key, class, now)
}

/// A failed guess: PENALTY more tokens of the request's own bucket.
pub fn penalise(key: u64, class: Class) {
    if !on() || class == Class::Read {
        return;
    }
    let now = now_ms();
    lock().penalise(key, class, now);
}

/// One accepted change of the state, asked immediately before its journal write. Lock order:
/// the caller holds the state write lock, and `LIMITS` never waits for that lock, so the two can
/// never wait for each other.
pub fn allow_change() -> bool {
    if !on() {
        return true;
    }
    let now = now_ms();
    let allowed = lock().allow_change(now);
    if !allowed {
        REFUSED_CHANGES.fetch_add(1, Ordering::Relaxed);
    }
    allowed
}

/// The changes refused since the last call; read by loop 0 for its report line. A plain load
/// first, so a quiet server does not write the counter on every round.
pub fn take_refused_changes() -> u64 {
    if REFUSED_CHANGES.load(Ordering::Relaxed) == 0 {
        return 0;
    }
    REFUSED_CHANGES.swap(0, Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::request::{self, Parsed};

    const W: Rate = WRITE;

    /// `n` distinct keys that all land in the same row as `first`.
    fn same_row(t: &Table, first: u64, n: usize) -> Vec<u64> {
        let row = t.row(first);
        let mut keys = vec![first];
        let mut k = first;
        while keys.len() < n {
            k += 1;
            if t.row(k) == row {
                keys.push(k);
            }
        }
        keys
    }

    fn drain_writes(t: &mut Table, key: u64, now_ms: u64) {
        for _ in 0..W.burst {
            assert!(t.take(key, W, 1, now_ms));
        }
        assert!(!t.take(key, W, 1, now_ms));
    }

    #[test]
    fn burst_then_refuse() {
        let mut t = Box::new(Table::new());
        t.set_salt(0x1234_5678);
        for _ in 0..40 {
            assert!(t.take(7, W, 1, 1_000));
        }
        assert!(!t.take(7, W, 1, 1_000));
    }

    #[test]
    fn refills_at_the_configured_rate() {
        let mut t = Box::new(Table::new());
        drain_writes(&mut t, 7, 1_000);
        assert!(!t.take(7, W, 1, 1_000 + 3_999));
        assert!(t.take(7, W, 1, 1_000 + 4_000));
        assert!(!t.take(7, W, 1, 1_000 + 4_000));
    }

    #[test]
    fn slow_refill_survives_frequent_touches() {
        let mut t = Box::new(Table::new());
        drain_writes(&mut t, 7, 0);
        // The client keeps trying every second; each refused try moves the timestamp, yet the
        // partial token must keep growing.
        for s in 1..4 {
            assert!(!t.take(7, W, 1, s * 1_000));
        }
        assert!(t.take(7, W, 1, 4_000));
    }

    #[test]
    fn refused_request_costs_nothing() {
        let mut t = Box::new(Table::new());
        assert!(t.take(7, W, 35, 0)); // 5 left
        assert!(!t.take(7, W, 6, 0));
        assert!(t.take(7, W, 5, 0));
        assert!(!t.take(7, W, 1, 0));
    }

    #[test]
    fn idle_slot_is_replaced_first() {
        let mut t = Box::new(Table::new());
        let k = same_row(&t, 1, 5);
        drain_writes(&mut t, k[0], 1); // oldest, but busy
        assert!(t.take(k[1], W, 1, 2)); // one write, refilled within 4 s: idle by t = 5,000
        drain_writes(&mut t, k[2], 3);
        drain_writes(&mut t, k[3], 4);
        assert!(t.take(k[4], W, 1, 5_000));
        assert!(t.find(k[1]).is_none());
        for &key in &[k[0], k[2], k[3], k[4]] {
            assert!(t.find(key).is_some());
        }
    }

    #[test]
    fn full_row_evicts_the_oldest() {
        let mut t = Box::new(Table::new());
        let k = same_row(&t, 1, 5);
        for (i, &key) in k[..4].iter().enumerate() {
            drain_writes(&mut t, key, 1 + i as u64);
        }
        assert!(t.take(k[4], W, 1, 5));
        assert!(t.find(k[0]).is_none());
        for &key in &k[1..] {
            assert!(t.find(key).is_some());
        }
    }

    #[test]
    fn evicted_client_starts_full() {
        let mut t = Box::new(Table::new());
        let k = same_row(&t, 1, 5);
        for (i, &key) in k[..4].iter().enumerate() {
            drain_writes(&mut t, key, 1 + i as u64);
        }
        assert!(t.take(k[4], W, 1, 5)); // evicts k[0]
        assert!(t.find(k[0]).is_none());
        // k[0] comes back (evicting k[1]) with a full burst again.
        drain_writes(&mut t, k[0], 6);
        assert!(t.find(k[1]).is_none());
    }

    /// A flood of distinct addresses never grows the table and never refuses a newcomer: memory
    /// is the 48 KB of the slots, and the worst a flood does is make the table forget.
    #[test]
    fn a_flood_of_addresses_is_forgotten_not_stored() {
        let mut t = Box::new(Table::new());
        t.set_salt(99);
        for key in 1..=100_000u64 {
            assert!(t.take(key, W, 1, key / 100), "a new client was refused");
        }
        assert_eq!(std::mem::size_of_val(&*t), 49_152 + 8);
    }

    #[test]
    fn charge_never_goes_below_zero() {
        let mut t = Box::new(Table::new());
        // Charging an unknown key does nothing and remembers nothing.
        t.charge(9, W, 5, 0);
        assert!(t.find(9).is_none());

        assert!(t.take(7, W, 1, 0)); // 39 left
        t.charge(7, W, 100, 0);
        assert!(!t.take(7, W, 1, 0));
        // Exactly zero, not negative: one token is back after one refill period.
        assert!(!t.take(7, W, 1, 3_999));
        assert!(t.take(7, W, 1, 4_000));
    }

    #[test]
    fn global_bucket_follows_the_same_rule() {
        let mut b = Bucket::empty();
        assert!(!b.take(CHANGES, 1, 0));
        b.fill(CHANGES, 0);
        for _ in 0..210 {
            assert!(b.take(CHANGES, 1, 0));
        }
        assert!(!b.take(CHANGES, 1, 0));
        assert!(!b.take(CHANGES, 1, 4_999));
        assert!(b.take(CHANGES, 1, 5_000));
        assert!(!b.take(CHANGES, 1, 5_000));
        // The cap holds however long the server was quiet.
        b.fill(CHANGES, 0);
        assert!(!b.take(CHANGES, 211, u64::MAX));
        assert!(b.take(CHANGES, 210, u64::MAX));
    }

    #[test]
    fn slot_is_24_bytes_and_table_is_49152() {
        assert_eq!(std::mem::size_of::<Slot>(), 24);
        assert_eq!(std::mem::size_of::<[Slot; ROWS * WAYS]>(), 49_152);
        assert_eq!(std::mem::size_of::<Table>(), 49_152 + 8); // plus the salt
        assert_eq!(std::mem::size_of::<Limits>(), 2 * (49_152 + 8) + 16);
    }

    // ---- The buckets as the server uses them, on a clock the test sets ----------------------

    /// The burst passes, the next request is refused, after the refill period it passes again.
    fn burst_refuse_wait(name: &str, take: &mut dyn FnMut(u64) -> bool, burst: u32, period_ms: u64) {
        let t0 = 10_000;
        for i in 0..burst {
            assert!(take(t0), "{name}: request {i} of the burst was refused");
        }
        assert!(!take(t0), "{name}: the request after the burst passed");
        assert!(!take(t0 + period_ms - 1), "{name}: a token came back too early");
        assert!(take(t0 + period_ms), "{name}: no token after the wait");
        assert!(!take(t0 + period_ms), "{name}: two tokens after one wait");
    }

    #[test]
    fn read_bucket_bites() {
        let mut t = Box::new(Table::new());
        burst_refuse_wait("read", &mut |now| t.take(5, READ, 1, now), 240, 50);
    }

    #[test]
    fn write_bucket_bites() {
        let mut l = Box::new(Limits::new());
        l.start(42, 0);
        burst_refuse_wait("write", &mut |now| l.allow(5, Class::Write, now), 40, 4_000);
    }

    #[test]
    fn login_bucket_bites() {
        let mut l = Box::new(Limits::new());
        l.start(42, 0);
        burst_refuse_wait("login", &mut |now| l.allow(5, Class::Login, now), 20, 10_000);
    }

    #[test]
    fn change_bucket_bites() {
        let mut l = Box::new(Limits::new());
        l.start(42, 0);
        burst_refuse_wait("changes", &mut |now| l.allow_change(now), 210, 5_000);
    }

    #[test]
    fn buckets_are_independent_and_per_client() {
        let mut l = Box::new(Limits::new());
        l.start(42, 0);
        for _ in 0..40 {
            assert!(l.allow(5, Class::Write, 0));
        }
        assert!(!l.allow(5, Class::Write, 0));
        // The same client can still log in; another client can still write; reads are not here.
        assert!(l.allow(5, Class::Login, 0));
        assert!(l.allow(6, Class::Write, 0));
        assert!(l.allow(5, Class::Read, 0));
        // Spending writes did not touch the server-wide bucket.
        for _ in 0..210 {
            assert!(l.allow_change(0));
        }
    }

    #[test]
    fn ten_wrong_guesses_then_refused() {
        let mut l = Box::new(Limits::new());
        l.start(42, 0);
        let mut answered = 0;
        for _ in 0..60 {
            if l.allow(5, Class::Write, 0) {
                answered += 1;
                l.penalise(5, Class::Write, 0); // the lookup found nothing
            }
        }
        assert_eq!(answered, 10);
    }

    #[test]
    fn classes_of_requests() {
        let cases = [
            ("GET", "/", Class::Read),
            ("HEAD", "/api/state", Class::Read),
            ("GET", "/api/mine", Class::Read),
            ("GET", "/api/account/login", Class::Read), // a wrong method: 405, cheap
            ("DELETE", "/api/register", Class::Read),
            ("POST", "/api/register", Class::Write),
            ("POST", "/api/lookup", Class::Write),
            ("POST", "/api/mine/cancel", Class::Write),
            ("POST", "/nothing", Class::Write),
            ("POST", "/api/account/reg", Class::Write),
            ("POST", "/api/account/login", Class::Login),
            ("POST", "/api/account/register", Class::Login),
        ];
        for (method, target, class) in cases {
            let raw = format!("{method} {target} HTTP/1.1\r\nHost: x\r\n\r\n");
            let Parsed::Complete(req) = request::parse(raw.as_bytes()) else { panic!("{raw:?}") };
            assert_eq!(Class::of(&req), class, "{method} {target}");
        }
    }

    #[test]
    fn retry_after_is_the_time_to_one_token() {
        assert_eq!(retry_secs(READ), 1);
        assert_eq!(retry_secs(WRITE), 4);
        assert_eq!(retry_secs(LOGIN), 10);
        assert_eq!(retry_secs(CHANGES), 5);
    }

    /// The check on the hot path: one lookup in the loop's own table, no allocation.
    #[test]
    fn a_read_check_allocates_nothing() {
        let mut t = Box::new(Table::new());
        let before = crate::alloc_count::snapshot();
        let mut passed = 0;
        for i in 0..1_000u64 {
            passed += t.take(i % 7, READ, 1, i) as u32;
        }
        let after = crate::alloc_count::snapshot();
        std::hint::black_box(passed);
        assert_eq!(after.0 - before.0, 0);
    }

    // ---- Open connections per client --------------------------------------------------------

    /// `n` distinct keys in the same row of the gate as `first`.
    fn same_gate_row(g: &Gate, first: u64, n: usize) -> Vec<u64> {
        let row = g.row(first);
        let mut keys = vec![first];
        let mut k = first;
        while keys.len() < n {
            k += 1;
            if g.row(k) == row {
                keys.push(k);
            }
        }
        keys
    }

    #[test]
    fn per_client_cap() {
        let mut g = Box::new(Gate::new());
        g.set_salt(7);
        let seats: Vec<u32> = (0..PER_CLIENT).map(|_| g.enter(5).unwrap()).collect();
        assert!(seats.iter().all(|&s| s != 0 && s == seats[0]), "{seats:?}");
        assert_eq!(g.enter(5), None, "one connection over the cap was admitted");
        // Another client is not affected.
        assert!(g.enter(6).is_some());
        // One closes, one more is admitted, and the cap holds again.
        g.leave(seats[0]);
        assert_eq!(g.enter(5), Some(seats[0]));
        assert_eq!(g.enter(5), None);
    }

    #[test]
    fn leave_frees_the_seat() {
        let mut g = Box::new(Gate::new());
        let k = same_gate_row(&g, 1, 5);
        let seats: Vec<u32> = k[..4].iter().map(|&key| g.enter(key).unwrap()).collect();
        // A fifth client in the full row is admitted, not counted.
        assert_eq!(g.enter(k[4]), Some(0));
        // When the first one's only connection closes, its seat goes to the next newcomer.
        g.leave(seats[0]);
        assert_eq!(g.enter(k[4]), Some(seats[0]));
    }

    #[test]
    fn full_row_admits_uncounted() {
        let mut g = Box::new(Gate::new());
        let k = same_gate_row(&g, 1, 5);
        for &key in &k[..4] {
            assert!(g.enter(key).unwrap() != 0);
        }
        for _ in 0..PER_CLIENT * 2 {
            assert_eq!(g.enter(k[4]), Some(0), "an uncounted client was refused");
        }
        // Leaving with 0 (not counted) changes nothing.
        g.leave(0);
        assert_eq!(g.enter(k[4]), Some(0));
    }

    #[test]
    fn leave_never_underflows() {
        let mut g = Box::new(Gate::new());
        let seat = g.enter(9).unwrap();
        g.leave(seat);
        g.leave(seat);
        g.leave(u32::MAX); // out of range: ignored
        for _ in 0..PER_CLIENT {
            assert_eq!(g.enter(9), Some(seat));
        }
        assert_eq!(g.enter(9), None);
    }

    /// A flood of distinct addresses that all hold a connection and never close it: every one is
    /// admitted, the gate never grows, and at most its 1,024 seats are counted; the rest pass
    /// uncounted. Memory is the 16 KB of the seats, by count, not by timing.
    #[test]
    fn a_flood_of_addresses_never_grows_the_gate() {
        let mut g = Box::new(Gate::new());
        g.set_salt(99);
        let mut counted = 0;
        for key in 1..=100_000u64 {
            let seat = g.enter(key).expect("a new client was refused");
            counted += (seat != 0) as u32;
        }
        assert_eq!(counted, (GATE_ROWS * WAYS) as u32);
        assert_eq!(std::mem::size_of::<Seat>(), 16);
        assert_eq!(std::mem::size_of::<Gate>(), 16_384 + 8);
    }

    #[test]
    fn entering_and_leaving_allocates_nothing() {
        let mut g = Box::new(Gate::new());
        let before = crate::alloc_count::snapshot();
        for i in 0..1_000u64 {
            let seat = g.enter(i % 7 + 1).unwrap_or(0);
            g.leave(seat);
        }
        let after = crate::alloc_count::snapshot();
        assert_eq!(after.0 - before.0, 0);
    }
}
