//! Rate limiting: token buckets in a table of fixed size.
//!
//! A token bucket allows short bursts but bounds the long-term rate. It holds at most `burst`
//! tokens, tokens drip in at a fixed rate, and every request spends some. When the bucket is
//! empty the request is refused.
//!
//! Every client gets two independent buckets (reads and writes). They live in a table built like
//! a 4-way set-associative CPU cache: 512 rows of 4 slots, 48 KB in total however many clients
//! appear. A client's key picks its row; when the row is full we forget the client that has
//! nothing worth remembering (both buckets full again), or else the one seen least recently.
//! A forgotten client simply starts again with full buckets, so the table fails open: whoever
//! fills it can never cause an innocent client to be refused.
//!
//! Time is always a parameter (`now_ms`, milliseconds since start-up). Nothing here reads the
//! clock, allocates or makes a system call, which keeps it cheap and the tests exact and instant.

// The server starts calling this in a later step; until then nothing outside the tests uses it.
#![allow(dead_code)]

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

/// The two kinds of request a client makes; the value is the index into `Slot::level`.
#[derive(Clone, Copy, PartialEq)]
pub enum Class {
    Read = 0,
    Write = 1,
}

/// Per client: reads 240 in a burst then 20 per second; writes 40 in a burst then 1 every 4 s.
pub const RATES: [Rate; 2] = [
    Rate { burst: 240, per_ms: 20_000 },
    Rate { burst: 40, per_ms: 250 },
];
/// The whole server: one accepted change per 5 seconds, 210 in a burst.
pub const CHANGES: Rate = Rate { burst: 210, per_ms: 200 };

/// Odd 64-bit constant (2^64 divided by the golden ratio). Multiplying by it mixes every bit of
/// the key into the top bits, which pick the row.
const MIX: u64 = 0x9E37_79B9_7F4A_7C15;

/// min(burst, level + elapsed * per_ms), in u64 arithmetic, saturating.
fn refill(level: u32, rate: Rate, elapsed_ms: u64) -> u32 {
    let cap = rate.burst as u64 * TOKEN;
    let gained = elapsed_ms.saturating_mul(rate.per_ms as u64);
    let level = (level as u64).saturating_add(gained);
    // The result is at most `cap`, which fits in u32 (see `Rate`).
    if level > cap { cap as u32 } else { level as u32 }
}

/// One remembered client: 8 + 8 + 2 * 4 = 24 bytes, no padding.
#[derive(Clone, Copy)]
struct Slot {
    /// The client's key; 0 marks an empty slot.
    key: u64,
    /// When the levels were last brought up to date.
    last_ms: u64,
    /// Millionths of a token, one level per `Class`.
    level: [u32; 2],
}

const EMPTY: Slot = Slot { key: 0, last_ms: 0, level: [0, 0] };

impl Slot {
    /// Brings both levels up to `now_ms`.
    fn refill(&mut self, now_ms: u64) {
        let elapsed = now_ms.saturating_sub(self.last_ms);
        self.level[0] = refill(self.level[0], RATES[0], elapsed);
        self.level[1] = refill(self.level[1], RATES[1], elapsed);
        self.last_ms = now_ms;
    }

    /// True if, at `now_ms`, both buckets would be full: forgetting this client loses nothing.
    fn idle(&self, now_ms: u64) -> bool {
        let elapsed = now_ms.saturating_sub(self.last_ms);
        refill(self.level[0], RATES[0], elapsed) as u64 == RATES[0].burst as u64 * TOKEN
            && refill(self.level[1], RATES[1], elapsed) as u64 == RATES[1].burst as u64 * TOKEN
    }
}

pub struct Table {
    /// Random at start-up, so nobody can choose keys that all land in one row.
    salt: u64,
    slots: [Slot; ROWS * WAYS],
}

impl Table {
    /// All zeros: as a `static` it costs no bytes in the executable, and its pages become
    /// resident only when touched. Do not build one on a thread's stack outside tests (48 KB).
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

    /// Spends `tokens` of `class` for `key`. Returns false, and spends nothing, if there are
    /// not enough.
    pub fn take(&mut self, key: u64, class: Class, tokens: u32, now_ms: u64) -> bool {
        // Key 0 marks an empty slot, so a real key 0 is folded onto key 1.
        let key = key.max(1);
        let i = match self.find(key) {
            Some(i) => {
                self.slots[i].refill(now_ms);
                i
            }
            None => {
                let i = self.victim(key, now_ms);
                self.slots[i] = Slot {
                    key,
                    last_ms: now_ms,
                    level: [
                        (RATES[0].burst as u64 * TOKEN) as u32,
                        (RATES[1].burst as u64 * TOKEN) as u32,
                    ],
                };
                i
            }
        };
        let level = &mut self.slots[i].level[class as usize];
        let cost = tokens as u64 * TOKEN;
        if (*level as u64) < cost {
            return false;
        }
        // cost <= level <= u32::MAX, so the cast is exact.
        *level -= cost as u32;
        true
    }

    /// Chooses the slot a new key replaces in its row: an empty one; else one whose buckets
    /// would both be full (nothing to remember); else the one seen least recently.
    fn victim(&self, key: u64, now_ms: u64) -> usize {
        let first = self.row(key);
        let row = first..first + WAYS;
        if let Some(i) = row.clone().find(|&i| self.slots[i].key == 0) {
            return i;
        }
        if let Some(i) = row.clone().find(|&i| self.slots[i].idle(now_ms)) {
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

    /// Takes away up to `tokens` of `class` from a remembered key, never going below zero.
    /// Used to make a failed guess cost more. An unknown key is left alone.
    pub fn charge(&mut self, key: u64, class: Class, tokens: u32, now_ms: u64) {
        let key = key.max(1);
        if let Some(i) = self.find(key) {
            // Refill first: subtracting from a stale full level would be undone by the cap.
            self.slots[i].refill(now_ms);
            let level = &mut self.slots[i].level[class as usize];
            let cost = (tokens as u64 * TOKEN).min(*level as u64);
            *level -= cost as u32;
        }
    }
}

/// One bucket with the same refill rule as the table, for limits on the whole server.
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
        self.level = (rate.burst as u64 * TOKEN) as u32;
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

#[cfg(test)]
mod tests {
    use super::*;

    const W: Class = Class::Write;
    const R: Class = Class::Read;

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
        for _ in 0..RATES[1].burst {
            assert!(t.take(key, W, 1, now_ms));
        }
        assert!(!t.take(key, W, 1, now_ms));
    }

    #[test]
    fn burst_then_refuse() {
        let mut t = Table::new();
        t.set_salt(0x1234_5678);
        for _ in 0..40 {
            assert!(t.take(7, W, 1, 1_000));
        }
        assert!(!t.take(7, W, 1, 1_000));
    }

    #[test]
    fn refills_at_the_configured_rate() {
        let mut t = Table::new();
        drain_writes(&mut t, 7, 1_000);
        assert!(!t.take(7, W, 1, 1_000 + 3_999));
        assert!(t.take(7, W, 1, 1_000 + 4_000));
        assert!(!t.take(7, W, 1, 1_000 + 4_000));
    }

    #[test]
    fn classes_are_independent() {
        let mut t = Table::new();
        drain_writes(&mut t, 7, 1_000);
        for _ in 0..240 {
            assert!(t.take(7, R, 1, 1_000));
        }
        assert!(!t.take(7, R, 1, 1_000));
        // Reads exhausted too, writes still empty: neither refilled the other.
        assert!(!t.take(7, W, 1, 1_000));
    }

    #[test]
    fn slow_refill_survives_frequent_touches() {
        let mut t = Table::new();
        drain_writes(&mut t, 7, 0);
        // The client keeps reading and trying to write every second; each touch moves the
        // timestamp, yet the partial write token must keep growing.
        for s in 1..4 {
            assert!(t.take(7, R, 1, s * 1_000));
            assert!(!t.take(7, W, 1, s * 1_000));
        }
        assert!(t.take(7, W, 1, 4_000));
    }

    #[test]
    fn refused_request_costs_nothing() {
        let mut t = Table::new();
        assert!(t.take(7, W, 35, 0)); // 5 left
        assert!(!t.take(7, W, 6, 0));
        assert!(t.take(7, W, 5, 0));
        assert!(!t.take(7, W, 1, 0));
    }

    #[test]
    fn idle_slot_is_replaced_first() {
        let mut t = Table::new();
        let k = same_row(&t, 1, 5);
        drain_writes(&mut t, k[0], 1); // oldest, but busy
        assert!(t.take(k[1], R, 1, 2)); // one read, refilled within 50 ms: idle by t = 100
        drain_writes(&mut t, k[2], 3);
        drain_writes(&mut t, k[3], 4);
        assert!(t.take(k[4], W, 1, 100));
        assert!(t.find(k[1]).is_none());
        for &key in &[k[0], k[2], k[3], k[4]] {
            assert!(t.find(key).is_some());
        }
    }

    #[test]
    fn full_row_evicts_the_oldest() {
        let mut t = Table::new();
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
        let mut t = Table::new();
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

    #[test]
    fn charge_never_goes_below_zero() {
        let mut t = Table::new();
        // Charging an unknown key does nothing and remembers nothing.
        t.charge(9, W, 5, 0);
        assert!(t.find(9).is_none());

        assert!(t.take(7, W, 1, 0)); // 39 left
        t.charge(7, W, 100, 0);
        assert!(!t.take(7, W, 1, 0));
        // Exactly zero, not negative: one token is back after one refill period.
        assert!(!t.take(7, W, 1, 3_999));
        assert!(t.take(7, W, 1, 4_000));
        // Reads were not touched.
        assert!(t.take(7, R, 240, 4_000));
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
    }
}
