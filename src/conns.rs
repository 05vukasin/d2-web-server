//! The connection table of the readiness loop: every open connection, found by a token in one
//! step, plus a deadline queue that closes silent connections.
//!
//! With one thread owning thousands of connections, a connection cannot be a thread with a stack.
//! It is a small record (`Conn`) in a slot of a vector. The loop names it by a `u64` token: the
//! slot index in the low 32 bits and the slot's generation in the high 32 bits. The generation
//! grows each time the slot is freed, so a late event carrying the token of a closed connection
//! finds nothing, even when a newer connection already lives in the same slot.
//!
//! Every connection waits the same number of seconds, so appending to the back of a doubly linked
//! list keeps it sorted by deadline: only the front ever needs checking. The same list, walked
//! from the front, gives the oldest connection when the table is full and room must be made.
//!
//! The table also keeps the count of open connections per client (`limit::Gate`, docs/HTTP.md
//! "Open connections per client"): the loop asks `enter` before it inserts a connection, and every
//! way out of the table passes through `remove_at`, which gives the count back. So no close can
//! forget it.
//!
//! This module makes no system calls of its own; the loop (src/event_loop.rs) does all the I/O.

use std::net::TcpStream;
use std::sync::Arc;

use crate::limit::Gate;

/// Marks "no slot" in the queue links.
const NONE: u32 = u32::MAX;

/// Slot indexes from here up are never handed out: the loop uses tokens with these low 32 bits
/// for its own purposes (the listener, the wake-up pipe and so on).
const RESERVED: u32 = 0xFFFF_FFFD;

/// Where a connection is in its life.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    /// Waiting for (the rest of) a request.
    Reading,
    /// A helper thread is working on the request.
    Handling,
    /// The response is being sent.
    Writing,
    /// The response is sent; reading what the peer still sends before closing.
    Draining,
}

/// The bytes still to be sent. Prepared responses are shared, never copied.
pub enum Output {
    Empty,
    /// Compiled into the binary.
    Static(&'static [u8]),
    /// Prepared once and shared between many connections.
    Shared(Arc<[u8]>),
    /// Built for this connection alone. A `Box<[u8]>` is 16 bytes, a `Vec<u8>` 24; the box keeps
    /// the whole enum at 24 bytes.
    Owned(Box<[u8]>),
}

impl Output {
    pub fn bytes(&self) -> &[u8] {
        match self {
            Output::Empty => &[],
            Output::Static(b) => b,
            Output::Shared(b) => b,
            Output::Owned(b) => b,
        }
    }
}

/// One open connection.
pub struct Conn {
    pub stream: TcpStream,
    pub state: State,
    /// Empty unless the request arrived in pieces (an empty Vec allocates nothing).
    pub input: Vec<u8>,
    pub output: Output,
    /// How many bytes of `output` are already sent.
    pub sent: u32,
    /// What `Gate::enter` returned for it, given back to `Gate::leave` when it is removed.
    seat: u32,
}

/// One place in the table. `prev` and `next` link the queued slots in deadline order.
struct Slot {
    generation: u32,
    prev: u32,
    next: u32,
    deadline: u32,
    /// Whether the slot is in the deadline queue. Free slots and disarmed connections are not.
    queued: bool,
    conn: Option<Conn>,
}

pub struct Conns {
    slots: Vec<Slot>,
    /// Indexes of empty slots, reused before the vector grows.
    free: Vec<u32>,
    /// Front (earliest deadline) and back of the queue, NONE when it is empty.
    head: u32,
    tail: u32,
    live: usize,
    max: usize,
    /// Open connections per client; None when the limits are off.
    gate: Option<Box<Gate>>,
}

impl Conns {
    pub fn new(max: usize) -> Conns {
        // Indexes at RESERVED and above must never appear in a token.
        let max = max.min(RESERVED as usize);
        Conns { slots: Vec::new(), free: Vec::new(), head: NONE, tail: NONE, live: 0, max, gate: None }
    }

    pub fn len(&self) -> usize {
        self.live
    }

    pub fn is_full(&self) -> bool {
        self.live >= self.max
    }

    /// Switches the count per client on (`limit::gate`).
    pub fn set_gate(&mut self, gate: Option<Box<Gate>>) {
        self.gate = gate;
    }

    /// One more connection of the client `key`, before it is inserted. None: refused, the client
    /// holds its share already. Else the seat to pass to `insert`, or to `leave` if the connection
    /// is not inserted after all. Without a gate everybody is admitted (seat 0, not counted).
    pub fn enter(&mut self, key: u64) -> Option<u32> {
        match &mut self.gate {
            Some(gate) => gate.enter(key),
            None => Some(0),
        }
    }

    /// Gives back a seat of `enter` whose connection never got into the table.
    pub fn leave(&mut self, seat: u32) {
        if let Some(gate) = &mut self.gate {
            gate.leave(seat);
        }
    }

    /// Stores the connection (state Reading) at the back of the deadline queue, with the seat
    /// `enter` gave it (0: not counted). Returns its token.
    pub fn insert(&mut self, stream: TcpStream, deadline: u32, seat: u32) -> u64 {
        // The caller checks is_full first and makes room; inserting into a full table is a bug.
        debug_assert!(!self.is_full(), "insert into a full connection table");
        let conn = Conn { stream, state: State::Reading, input: Vec::new(), output: Output::Empty, sent: 0, seat };
        let index = match self.free.pop() {
            Some(index) => index,
            None => {
                self.slots.push(Slot {
                    generation: 0,
                    prev: NONE,
                    next: NONE,
                    deadline: 0,
                    queued: false,
                    conn: None,
                });
                (self.slots.len() - 1) as u32
            }
        };
        let slot = &mut self.slots[index as usize];
        slot.conn = Some(conn);
        slot.deadline = deadline;
        self.live += 1;
        self.link_back(index);
        token(self.slots[index as usize].generation, index)
    }

    /// None if the token is stale: the connection was closed, maybe its slot reused.
    pub fn get(&mut self, token: u64) -> Option<&mut Conn> {
        let index = self.find(token)?;
        self.slots[index as usize].conn.as_mut()
    }

    /// Takes the connection out. Dropping the returned Conn closes the socket.
    pub fn remove(&mut self, token: u64) -> Option<Conn> {
        let index = self.find(token)?;
        self.remove_at(index)
    }

    /// Moves it to the back of the queue with a new deadline (queues it if it was out).
    pub fn rearm(&mut self, token: u64, deadline: u32) {
        if let Some(index) = self.find(token) {
            self.unlink(index);
            self.slots[index as usize].deadline = deadline;
            self.link_back(index);
        }
    }

    /// Takes it out of the queue: no deadline while a helper thread works on it.
    pub fn disarm(&mut self, token: u64) {
        if let Some(index) = self.find(token) {
            self.unlink(index);
        }
    }

    /// The earliest deadline, if any connection is queued.
    pub fn next_deadline(&self) -> Option<u32> {
        if self.head == NONE {
            None
        } else {
            Some(self.slots[self.head as usize].deadline)
        }
    }

    /// Removes and returns the front connection if its deadline is <= now.
    pub fn pop_expired(&mut self, now: u32) -> Option<Conn> {
        if self.head == NONE || self.slots[self.head as usize].deadline > now {
            return None;
        }
        self.remove_at(self.head)
    }

    /// Removes and returns the oldest queued connection still in state Reading.
    pub fn evict_oldest_reading(&mut self) -> Option<Conn> {
        // Connections in other states ahead of it are few: Writing is rare and Handling is not
        // queued at all, so this walk is short.
        let mut index = self.head;
        while index != NONE {
            let slot = &self.slots[index as usize];
            let reading = matches!(&slot.conn, Some(conn) if conn.state == State::Reading);
            let next = slot.next;
            if reading {
                return self.remove_at(index);
            }
            index = next;
        }
        None
    }

    /// Tokens of every live connection, for shutdown.
    pub fn tokens(&self) -> Vec<u64> {
        let mut out = Vec::with_capacity(self.live);
        for (index, slot) in self.slots.iter().enumerate() {
            if slot.conn.is_some() {
                out.push(token(slot.generation, index as u32));
            }
        }
        out
    }

    /// Splits the token and checks it still names a live connection. Every stale case is None.
    fn find(&self, token: u64) -> Option<u32> {
        let index = token as u32; // low 32 bits
        let generation = (token >> 32) as u32;
        let slot = self.slots.get(index as usize)?;
        if slot.generation != generation || slot.conn.is_none() {
            return None;
        }
        Some(index)
    }

    /// Frees a live slot: out of the queue, connection taken, generation bumped, index reusable.
    fn remove_at(&mut self, index: u32) -> Option<Conn> {
        self.unlink(index);
        let slot = &mut self.slots[index as usize];
        let conn = slot.conn.take()?;
        // From now on every token issued for this slot so far is stale.
        slot.generation = slot.generation.wrapping_add(1);
        self.free.push(index);
        self.live -= 1;
        self.leave(conn.seat);
        Some(conn)
    }

    /// Appends the slot at the back of the queue. It must not be queued already.
    fn link_back(&mut self, index: u32) {
        let tail = self.tail;
        let slot = &mut self.slots[index as usize];
        slot.prev = tail;
        slot.next = NONE;
        slot.queued = true;
        if tail == NONE {
            self.head = index;
        } else {
            self.slots[tail as usize].next = index;
        }
        self.tail = index;
    }

    /// Takes the slot out of the queue; does nothing if it is not queued.
    fn unlink(&mut self, index: u32) {
        let slot = &mut self.slots[index as usize];
        if !slot.queued {
            return;
        }
        let (prev, next) = (slot.prev, slot.next);
        slot.prev = NONE;
        slot.next = NONE;
        slot.queued = false;
        if prev == NONE {
            self.head = next;
        } else {
            self.slots[prev as usize].next = next;
        }
        if next == NONE {
            self.tail = prev;
        } else {
            self.slots[next as usize].prev = prev;
        }
    }
}

fn token(generation: u32, index: u32) -> u64 {
    (generation as u64) << 32 | index as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::net::TcpListener;

    /// A real loopback connection: the server side goes into the table, the client side is
    /// returned so a test can see when the server side closes.
    fn pair(listener: &TcpListener) -> (TcpStream, TcpStream) {
        let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (server, _) = listener.accept().unwrap();
        (server, client)
    }

    fn listener() -> TcpListener {
        TcpListener::bind("127.0.0.1:0").unwrap()
    }

    #[test]
    fn insert_get_remove() {
        let l = listener();
        let mut conns = Conns::new(4);
        let (s, _c) = pair(&l);
        let t = conns.insert(s, 10, 0);
        assert_eq!(conns.len(), 1);
        let conn = conns.get(t).unwrap();
        assert_eq!(conn.state, State::Reading);
        assert!(conn.input.is_empty());
        assert_eq!(conn.output.bytes(), b"");
        assert_eq!(conn.sent, 0);
        conn.state = State::Writing;
        assert_eq!(conns.get(t).unwrap().state, State::Writing);
        assert!(conns.remove(t).is_some());
        assert_eq!(conns.len(), 0);
        assert!(conns.get(t).is_none());
        assert!(conns.remove(t).is_none());
        assert_eq!(conns.next_deadline(), None);
        // A token for a slot that never existed.
        assert!(conns.get(7).is_none());
    }

    #[test]
    fn stale_token_finds_nothing() {
        let l = listener();
        let mut conns = Conns::new(4);
        let (s1, _c1) = pair(&l);
        let old = conns.insert(s1, 10, 0);
        conns.remove(old).unwrap();
        let (s2, _c2) = pair(&l);
        let new = conns.insert(s2, 10, 0);
        // Same slot, different generation.
        assert_eq!(old as u32, new as u32);
        assert_ne!(old, new);
        assert!(conns.get(old).is_none());
        assert!(conns.remove(old).is_none());
        conns.rearm(old, 99);
        conns.disarm(old);
        assert_eq!(conns.next_deadline(), Some(10));
        assert!(conns.get(new).is_some());
        assert_eq!(conns.tokens(), vec![new]);
    }

    #[test]
    fn queue_is_ordered_and_pops_only_expired() {
        let l = listener();
        let mut conns = Conns::new(8);
        let mut keep = Vec::new();
        let mut tokens = Vec::new();
        for deadline in [5, 6, 7] {
            let (s, c) = pair(&l);
            keep.push(c);
            tokens.push(conns.insert(s, deadline, 0));
        }
        assert_eq!(conns.next_deadline(), Some(5));
        assert!(conns.pop_expired(4).is_none());
        assert!(conns.pop_expired(5).is_some());
        assert!(conns.get(tokens[0]).is_none());
        assert_eq!(conns.next_deadline(), Some(6));
        assert!(conns.pop_expired(6).is_some());
        assert!(conns.pop_expired(6).is_none());
        assert_eq!(conns.next_deadline(), Some(7));
        assert!(conns.pop_expired(100).is_some());
        assert!(conns.pop_expired(100).is_none());
        assert_eq!(conns.next_deadline(), None);
        assert_eq!(conns.len(), 0);
    }

    #[test]
    fn rearm_moves_to_the_back() {
        let l = listener();
        let mut conns = Conns::new(8);
        let (s1, _c1) = pair(&l);
        let (s2, _c2) = pair(&l);
        let (s3, _c3) = pair(&l);
        let a = conns.insert(s1, 5, 0);
        let b = conns.insert(s2, 5, 0);
        let c = conns.insert(s3, 6, 0);
        conns.rearm(a, 9);
        assert_eq!(conns.next_deadline(), Some(5));
        // b, then c, then a.
        conns.pop_expired(5).unwrap();
        assert!(conns.get(b).is_none());
        conns.pop_expired(6).unwrap();
        assert!(conns.get(c).is_none());
        assert_eq!(conns.next_deadline(), Some(9));
        assert!(conns.pop_expired(8).is_none());
        conns.pop_expired(9).unwrap();
        assert!(conns.get(a).is_none());
        // Rearming the only (back) connection keeps the queue intact.
        let (s4, _c4) = pair(&l);
        let d = conns.insert(s4, 10, 0);
        conns.rearm(d, 11);
        conns.rearm(d, 12);
        assert_eq!(conns.next_deadline(), Some(12));
    }

    #[test]
    fn disarmed_connection_never_expires() {
        let l = listener();
        let mut conns = Conns::new(8);
        let (s1, _c1) = pair(&l);
        let (s2, _c2) = pair(&l);
        let a = conns.insert(s1, 5, 0);
        let b = conns.insert(s2, 6, 0);
        conns.disarm(a);
        conns.disarm(a); // twice is harmless
        assert_eq!(conns.next_deadline(), Some(6));
        conns.pop_expired(u32::MAX).unwrap();
        assert!(conns.get(b).is_none());
        assert!(conns.pop_expired(u32::MAX).is_none());
        assert_eq!(conns.next_deadline(), None);
        assert!(conns.get(a).is_some());
        assert_eq!(conns.len(), 1);
        // Rearming queues it again.
        conns.rearm(a, 20);
        assert_eq!(conns.next_deadline(), Some(20));
        assert!(conns.pop_expired(20).is_some());
        assert_eq!(conns.len(), 0);
    }

    #[test]
    fn evicts_oldest_reading_and_skips_writing() {
        let l = listener();
        let mut conns = Conns::new(8);
        let (s1, _c1) = pair(&l);
        let (s2, _c2) = pair(&l);
        let (s3, _c3) = pair(&l);
        let a = conns.insert(s1, 5, 0);
        let b = conns.insert(s2, 6, 0);
        let c = conns.insert(s3, 7, 0);
        conns.get(a).unwrap().state = State::Writing;
        conns.get(b).unwrap().state = State::Handling;
        conns.disarm(b);
        let evicted = conns.evict_oldest_reading().unwrap();
        assert_eq!(evicted.state, State::Reading);
        assert!(conns.get(c).is_none());
        assert!(conns.get(a).is_some());
        assert!(conns.get(b).is_some());
        // No queued connection is Reading any more.
        assert!(conns.evict_oldest_reading().is_none());
        assert_eq!(conns.len(), 2);
    }

    #[test]
    fn full_table_reports_full() {
        let l = listener();
        let mut conns = Conns::new(2);
        let mut keep = Vec::new();
        assert!(!conns.is_full());
        let (s1, c1) = pair(&l);
        let (s2, c2) = pair(&l);
        keep.push(c1);
        keep.push(c2);
        let a = conns.insert(s1, 1, 0);
        assert!(!conns.is_full());
        conns.insert(s2, 1, 0);
        assert!(conns.is_full());
        conns.remove(a);
        assert!(!conns.is_full());
    }

    #[test]
    fn slots_are_reused() {
        let l = listener();
        let mut conns = Conns::new(100);
        let mut live = std::collections::VecDeque::new();
        let mut clients = std::collections::VecDeque::new();
        for round in 0..1000u32 {
            // Keep at most 10 live: close the oldest before opening a new one.
            if live.len() == 10 {
                let t = live.pop_front().unwrap();
                assert!(conns.remove(t).is_some());
                clients.pop_front();
            }
            let (s, c) = pair(&l);
            clients.push_back(c);
            live.push_back(conns.insert(s, round, 0));
        }
        assert_eq!(conns.len(), 10);
        assert!(conns.slots.len() <= 10, "slots: {}", conns.slots.len());
        let mut tokens = conns.tokens();
        let mut expected: Vec<u64> = live.into_iter().collect();
        tokens.sort();
        expected.sort();
        assert_eq!(tokens, expected);
    }

    #[test]
    fn slot_is_small() {
        assert!(std::mem::size_of::<Slot>() <= 96, "{}", std::mem::size_of::<Slot>());
        assert_eq!(std::mem::size_of::<Output>(), 24);
    }

    #[test]
    fn removing_closes_the_socket() {
        let l = listener();
        let mut conns = Conns::new(2);
        let (s, mut c) = pair(&l);
        let t = conns.insert(s, 1, 0);
        drop(conns.remove(t).unwrap());
        let mut buf = [0u8; 8];
        assert_eq!(c.read(&mut buf).unwrap(), 0);
    }

    /// Every way out of the table gives the client's seat back: removed, expired, evicted.
    #[test]
    fn every_close_gives_the_seat_back() {
        let l = listener();
        let mut conns = Conns::new(8);
        conns.set_gate(Some(Box::new(Gate::new())));
        let mut keep = Vec::new();
        let mut tokens = Vec::new();
        for _ in 0..crate::limit::PER_CLIENT {
            let seat = conns.enter(5).unwrap();
            assert!(seat != 0);
            if tokens.len() < 3 {
                let (s, c) = pair(&l);
                keep.push(c);
                tokens.push(conns.insert(s, 10 + tokens.len() as u32, seat));
            }
        }
        assert_eq!(conns.enter(5), None);
        conns.remove(tokens[1]).unwrap();
        let seat = conns.enter(5).unwrap();
        assert_eq!(conns.enter(5), None);
        conns.leave(seat);
        conns.pop_expired(10).unwrap();
        conns.evict_oldest_reading().unwrap();
        for _ in 0..3 {
            assert!(conns.enter(5).is_some());
        }
        assert_eq!(conns.enter(5), None);
    }
}
