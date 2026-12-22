//! `loadgen run`: sends load in one of two ways and prints one result line.
//!
//! - Closed loop (`--conns C`): C threads, each sends the next request as soon as the previous one
//!   has been answered. It answers "how many requests per second can the server finish?".
//! - Open loop (`--rate R`): request number `i` is due at `start + i / R`, whether or not earlier
//!   ones have been answered. Its latency is measured from the moment it was due, not from the
//!   moment it was sent, so a server that freezes is charged for every visitor who would have
//!   been waiting ("coordinated omission", see `docs/LOADGEN.md`).
//!
//! Both modes run the same `worker`; the only difference is how the start time of the next
//! request is chosen. Every thread owns its totals and its response buffer and hands the totals
//! back when it ends; the main thread merges them. There are no locks on the hot path.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Barrier, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use crate::exchange::{exchange, Failure};
use crate::hist::Hist;
use crate::limits::Kernel;

/// The request kinds of the scenario `mix`, in the order of `Plan::requests`.
pub const MIX: [&str; 4] = ["page", "state", "register-full", "state-304"];

/// After the end of the run, workers keep starting overdue requests for at most this long;
/// requests that are still not started then are reported as `dropped`.
const GRACE: Duration = Duration::from_secs(5);

/// A request started more than this much after its due time counts as `late`.
const LATE: Duration = Duration::from_micros(1000);

pub enum Mode {
    Closed { conns: usize },
    Open { rate: u64, workers: usize },
}

pub enum Limit {
    /// The length of the measured window, after the warm-up.
    Time(Duration),
    /// Exactly this many exchanges, no warm-up (closed loop only).
    Count(u64),
}

/// One request kind, ready to send: its bytes and the status its priming answer had.
pub struct Prepared {
    /// The template name; nothing in the run reads it yet, it is there for whoever inspects a plan.
    #[allow(dead_code)]
    pub name: &'static str,
    pub bytes: Vec<u8>,
    pub expected: u16,
}

pub struct Plan {
    pub addr: SocketAddr,
    pub requests: Vec<Prepared>,
    /// The request kind for exchange `i` is `requests[slots[i % slots.len()]]`.
    pub slots: Vec<usize>,
    pub mode: Mode,
    pub warmup: Duration,
    pub limit: Limit,
    pub timeout: Duration,
}

/// What one thread saw; the main thread merges them. Histograms are in microseconds.
pub struct Totals {
    /// Successful exchanges: from the due time (open loop) or the start (closed loop) to the end.
    pub latency: Hist,
    pub connect: Hist,
    /// Successful exchanges: from the actual start to the end.
    pub service: Hist,
    /// How late every recorded request was started.
    pub lag: Hist,
    pub ok: u64,
    /// The seven failures of `exchange::Failure` by `Failure::index`, then "wrong status".
    pub errors: [u64; 8],
    /// Every exchange performed, including warm-up (priming is added by `main.rs`).
    pub issued: u64,
    pub bytes_in: u64,
    pub bytes_out: u64,
    pub late: u64,
}

/// Index of the "wrong status" counter in `Totals::errors`.
const WRONG_STATUS: usize = Failure::COUNT;

impl Totals {
    pub fn new() -> Totals {
        Totals {
            latency: Hist::new(),
            connect: Hist::new(),
            service: Hist::new(),
            lag: Hist::new(),
            ok: 0,
            errors: [0; 8],
            issued: 0,
            bytes_in: 0,
            bytes_out: 0,
            late: 0,
        }
    }

    fn merge(&mut self, other: &Totals) {
        self.latency.merge(&other.latency);
        self.connect.merge(&other.connect);
        self.service.merge(&other.service);
        self.lag.merge(&other.lag);
        self.ok += other.ok;
        for (a, b) in self.errors.iter_mut().zip(other.errors.iter()) {
            *a += b;
        }
        self.issued += other.issued;
        self.bytes_in += other.bytes_in;
        self.bytes_out += other.bytes_out;
        self.late += other.late;
    }

    /// Exchanges in the measured window, successful or not.
    fn requests(&self) -> u64 {
        self.ok + self.errors.iter().sum::<u64>()
    }
}

/// What the threads share: the next request index, and the start time, which the main thread
/// sets after every thread exists, just before the barrier lets them all go together.
struct Shared {
    counter: AtomicU64,
    start: OnceLock<Instant>,
    barrier: Barrier,
}

/// 100 slots chosen by the request index, so that no random numbers are needed:
/// `i % 100` in {0, 20, 40, 60, 80} is `page`, in {10, 30, 50, 70} is `state`, 90 is
/// `register-full`, every other value is `state-304`. Values are indices into `MIX`.
pub fn mix_slots() -> Vec<usize> {
    (0..100)
        .map(|i| match i {
            90 => 2,
            _ if i % 20 == 0 => 0,
            _ if i % 10 == 0 => 1,
            _ => 3,
        })
        .collect()
}

/// When request `i` is due, counted from the start, at `rate` requests per second. Computed from
/// `i` every time (never by adding an interval repeatedly), so rounding does not accumulate.
/// `i * 1_000_000_000` overflows `u64` only after 18 billion requests, far beyond any run.
fn due_offset(i: u64, rate: u64) -> Duration {
    Duration::from_nanos(i * 1_000_000_000 / rate)
}

/// Sleeps until shortly before `due`, then spins until the clock reaches it. A sleep alone
/// overshoots by tens of microseconds (Linux timer slack is 50 microseconds by default, plus
/// scheduling delay), which at high rates is a whole interval.
fn wait_until(due: Instant) {
    let now = Instant::now();
    if due > now && due - now > Duration::from_micros(200) {
        thread::sleep(due - now - Duration::from_micros(100));
    }
    while Instant::now() < due {
        std::hint::spin_loop();
    }
}

fn micros(d: Duration) -> u64 {
    d.as_micros() as u64
}

/// One thread of either mode. Repeats: take the next index, decide when that request starts,
/// perform the exchange, record it if it belongs to the measured window.
fn worker(plan: &Plan, shared: &Shared) -> Totals {
    let mut totals = Totals::new();
    let mut buf = Vec::with_capacity(16 * 1024);
    shared.barrier.wait();
    // The main thread sets the start before it reaches the barrier, so it is always set here.
    let start = *shared.start.get().expect("start is set before the barrier opens");
    let measured_from = start + plan.warmup;
    // The end of the measured window; a run limited by count has none.
    let end = match plan.limit {
        Limit::Time(d) => Some(measured_from + d),
        Limit::Count(_) => None,
    };
    loop {
        let i = shared.counter.fetch_add(1, Ordering::Relaxed);
        // With a count, the counter decides: indices >= n are not executed, so exactly n
        // exchanges happen whatever the number of threads.
        if let Limit::Count(n) = plan.limit {
            if i >= n {
                break;
            }
        }
        // The moment this request should start: now (closed loop) or its due time (open loop).
        let begin = match plan.mode {
            Mode::Closed { .. } => {
                let now = Instant::now();
                if end.is_some_and(|e| now >= e) {
                    break;
                }
                now
            }
            Mode::Open { rate, .. } => {
                let due = start + due_offset(i, rate);
                if end.is_some_and(|e| due >= e) {
                    break;
                }
                // Too far behind: stop taking indices; the rest are reported as dropped.
                if end.is_some_and(|e| Instant::now() >= e + GRACE) {
                    break;
                }
                wait_until(due);
                due
            }
        };
        let sent = Instant::now();
        let request = &plan.requests[plan.slots[(i % plan.slots.len() as u64) as usize]];
        let result = exchange(&plan.addr, &request.bytes, plan.timeout, &mut buf);
        totals.issued += 1;
        // Warm-up: sent and counted in `issued`, but in no other number.
        if begin < measured_from {
            continue;
        }
        let lag = sent.saturating_duration_since(begin);
        totals.lag.record(micros(lag));
        if lag > LATE {
            totals.late += 1;
        }
        match result {
            Ok(o) if o.status == request.expected => {
                totals.ok += 1;
                // `o.total` runs from just before connect to the end of the stream. Adding the
                // lag makes the open-loop latency start at the due time; in closed loop it is 0.
                totals.latency.record(micros(lag + o.total));
                totals.service.record(micros(o.total));
                totals.connect.record(micros(o.connect));
                totals.bytes_out += request.bytes.len() as u64;
                totals.bytes_in += (o.head_bytes + o.body_bytes) as u64;
            }
            Ok(_) => totals.errors[WRONG_STATUS] += 1,
            Err(f) => totals.errors[f.index()] += 1,
        }
    }
    totals
}

/// Runs the plan. Returns the merged totals, the length of the measured window, the number
/// of scheduled requests that were never started (open loop; 0 in closed loop) and what the
/// kernel's counters did during the run.
pub fn run(plan: &Plan) -> (Totals, Duration, u64, Kernel) {
    let threads = match plan.mode {
        Mode::Closed { conns } => conns,
        Mode::Open { workers, .. } => workers,
    };
    let shared = Shared { counter: AtomicU64::new(0), start: OnceLock::new(), barrier: Barrier::new(threads + 1) };
    let mut totals = Totals::new();
    // The kernel's counters just before the first worker exists and just after the last one
    // has stopped; reading /proc takes a moment, so neither reading is inside the measured window.
    let before = Kernel::read();
    let mut start = Instant::now();
    thread::scope(|scope| {
        let mut handles = Vec::with_capacity(threads);
        for _ in 0..threads {
            // Thousands of workers must not reserve 8 MB of address space each.
            let handle = thread::Builder::new()
                .stack_size(128 * 1024)
                .spawn_scoped(scope, || worker(plan, &shared))
                // Without its threads the tool cannot measure anything; stopping is all it can do.
                .expect("cannot start a worker thread");
            handles.push(handle);
        }
        // Every thread exists now: set the start, then let them all begin together.
        start = Instant::now();
        // Nobody else sets it, so this cannot fail.
        shared.start.set(start).expect("start is set once");
        shared.barrier.wait();
        for h in handles {
            // A worker panics only on a bug in this file; then the result would be wrong anyway.
            totals.merge(&h.join().expect("a worker thread panicked"));
        }
    });
    let kernel = Kernel::read().minus(&before);
    let measured = match plan.limit {
        Limit::Time(d) => d,
        // With a count there is no window: report the wall time of the whole run.
        Limit::Count(_) => start.elapsed(),
    };
    let dropped = match (&plan.mode, &plan.limit) {
        (Mode::Open { rate, .. }, Limit::Time(d)) => {
            // Indices whose due time is before the end: i * 1e9 / rate < window in nanoseconds,
            // that is i < window * rate / 1e9. The product can exceed u64 for long runs at high
            // rates, so this one calculation uses u128.
            let window = (plan.warmup + *d).as_nanos();
            let scheduled = (window * *rate as u128).div_ceil(1_000_000_000) as u64;
            scheduled.saturating_sub(totals.issued)
        }
        _ => 0,
    };
    (totals, measured, dropped, kernel)
}

/// True when the kernel, not the server, limited the run: a full accept or SYN queue, a
/// retransmitted handshake (each costs one second), a connection reset for lack of memory, or
/// the generator running out of local ports. Every one of these is 0 in a healthy run.
pub fn os_limited(delta: &Kernel, err_ports: u64) -> bool {
    [delta.listen_overflows, delta.listen_drops, delta.reqq_drops, delta.reqq_cookies, delta.syn_retrans, delta.abort_mem]
        .iter()
        .any(|v| v.is_some_and(|n| n > 0))
        || err_ports > 0
}

/// The one result line. Fields are always all present and always in this order.
pub fn format_line(
    scenario: &str,
    headers: &str,
    plan: &Plan,
    totals: &Totals,
    measured: Duration,
    dropped: u64,
    kernel: &Kernel,
) -> String {
    let (mode, conns, rate, workers) = match plan.mode {
        Mode::Closed { conns } => ("closed", conns, 0, 0),
        Mode::Open { rate, workers } => ("open", 0, rate, workers),
    };
    let secs = measured.as_secs_f64();
    let rps = if secs > 0.0 { totals.ok as f64 / secs } else { 0.0 };
    // Integer mean per successful exchange.
    let per_ok = |total: u64| if totals.ok == 0 { 0 } else { total / totals.ok };
    let e = &totals.errors;
    let (lat, svc) = (&totals.latency, &totals.service);
    format!(
        "run mode={mode} scenario={scenario} headers={headers} conns={conns} rate={rate} workers={workers} \
         warmup_s={} duration_s={secs:.3} issued={} requests={} ok={} rps={rps:.1} \
         err_connect={} err_timeout={} err_reset={} err_ports={} err_malformed={} err_length={} \
         err_status={} err_other={} req_bytes={} resp_bytes={} bytes_out={} bytes_in={} \
         p50_us={} p90_us={} p99_us={} p999_us={} max_us={} mean_us={} conn_p50_us={} conn_p99_us={} \
         svc_p50_us={} svc_p99_us={} lag_p99_us={} late={} dropped={dropped} {} os_limited={}",
        plan.warmup.as_secs_f64(),
        totals.issued,
        totals.requests(),
        totals.ok,
        e[Failure::Connect.index()],
        e[Failure::Timeout.index()],
        e[Failure::Reset.index()],
        e[Failure::Ports.index()],
        e[Failure::Malformed.index()],
        e[Failure::Length.index()],
        e[WRONG_STATUS],
        e[Failure::Other.index()],
        per_ok(totals.bytes_out),
        per_ok(totals.bytes_in),
        totals.bytes_out,
        totals.bytes_in,
        lat.percentile(50.0),
        lat.percentile(90.0),
        lat.percentile(99.0),
        lat.percentile(99.9),
        lat.max(),
        lat.mean(),
        totals.connect.percentile(50.0),
        totals.connect.percentile(99.0),
        svc.percentile(50.0),
        svc.percentile(99.0),
        totals.lag.percentile(99.0),
        totals.late,
        kernel.delta_fields(),
        os_limited(kernel, e[Failure::Ports.index()]) as u8,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    #[test]
    fn mix_has_the_documented_weights() {
        let slots = mix_slots();
        assert_eq!(slots.len(), 100);
        let count = |name: &str| slots.iter().filter(|&&s| MIX[s] == name).count();
        assert_eq!(count("page"), 5);
        assert_eq!(count("state"), 4);
        assert_eq!(count("register-full"), 1);
        assert_eq!(count("state-304"), 90);
        assert_eq!(MIX[slots[90]], "register-full");
        assert_eq!(MIX[slots[40]], "page");
        assert_eq!(MIX[slots[70]], "state");
    }

    #[test]
    fn due_times_do_not_drift() {
        assert_eq!(due_offset(3_000_000, 3), Duration::from_secs(1_000_000));
        assert_eq!(due_offset(1, 3), Duration::from_nanos(333_333_333));
        assert_eq!(due_offset(2, 3), Duration::from_nanos(666_666_666));
    }

    fn plan(addr: SocketAddr, mode: Mode, limit: Limit) -> Plan {
        Plan {
            addr,
            requests: vec![Prepared { name: "state-304", bytes: b"GET / HTTP/1.1\r\nHost: x\r\n\r\n".to_vec(), expected: 304 }],
            slots: vec![0],
            mode,
            warmup: Duration::ZERO,
            limit,
            timeout: Duration::from_secs(5),
        }
    }

    #[test]
    fn result_line_has_every_field_in_order() {
        let mut t = Totals::new();
        for v in [10, 20, 30] {
            t.latency.record(v);
            t.service.record(v);
            t.connect.record(5);
            t.lag.record(0);
        }
        t.ok = 3;
        t.errors[Failure::Connect.index()] = 1;
        t.errors[WRONG_STATUS] = 2;
        t.issued = 7;
        t.bytes_out = 3 * 439;
        t.bytes_in = 3 * 74;
        let p = plan("127.0.0.1:1".parse().unwrap(), Mode::Closed { conns: 2 }, Limit::Count(6));
        let k = Kernel { passive_opens: Some(7), out_rsts: Some(1), conntrack: Some(-2), ..Kernel::default() };
        let line = format_line("state-304", "browser", &p, &t, Duration::from_secs(2), 0, &k);
        assert_eq!(
            line,
            "run mode=closed scenario=state-304 headers=browser conns=2 rate=0 workers=0 warmup_s=0 \
             duration_s=2.000 issued=7 requests=6 ok=3 rps=1.5 err_connect=1 err_timeout=0 err_reset=0 \
             err_ports=0 err_malformed=0 err_length=0 err_status=2 err_other=0 req_bytes=439 resp_bytes=74 \
             bytes_out=1317 bytes_in=222 p50_us=20 p90_us=30 p99_us=30 p999_us=30 max_us=30 mean_us=20 \
             conn_p50_us=5 conn_p99_us=5 svc_p50_us=20 svc_p99_us=30 lag_p99_us=0 late=0 dropped=0 \
             k_listen_overflows=na k_listen_drops=na k_reqq_drops=na k_reqq_cookies=na k_syn_retrans=na \
             k_retrans_segs=na k_tw_overflow=na k_abort_mem=na k_attempt_fails=na k_estab_resets=na \
             k_out_rsts=1 k_passive_opens=7 k_conntrack=-2 os_limited=0"
        );
    }

    /// A one-thread server that answers 304 to every connection, but sleeps 300 ms before
    /// answering the 30th. It runs until the test process ends.
    fn stalling_server() -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        thread::spawn(move || {
            for (n, stream) in listener.incoming().enumerate() {
                let Ok(mut s) = stream else { continue };
                // Read the whole request first, so that closing sends a normal FIN, not a reset.
                let mut req = Vec::new();
                let mut chunk = [0u8; 1024];
                while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                    match s.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(k) => req.extend_from_slice(&chunk[..k]),
                    }
                }
                if n + 1 == 30 {
                    thread::sleep(Duration::from_millis(300));
                }
                let _ = s.write_all(b"HTTP/1.1 304 Not Modified\r\nConnection: close\r\n\r\n");
            }
        });
        addr
    }

    #[test]
    fn open_loop_charges_a_stall_to_every_request_that_was_due() {
        // Open loop: about 60 of the 300 requests were due during the stall, and each is charged
        // from its due time, so the corrected p90 is large while the service time stays small.
        let open = plan(stalling_server(), Mode::Open { rate: 200, workers: 64 }, Limit::Time(Duration::from_millis(1500)));
        let (t, _, dropped, _) = run(&open);
        assert!(t.ok >= 280, "ok={}", t.ok);
        assert_eq!(dropped, 0);
        assert!(t.latency.percentile(90.0) >= 100_000, "open p90={}", t.latency.percentile(90.0));
        assert!(t.service.percentile(50.0) < 50_000, "open svc_p50={}", t.service.percentile(50.0));

        // Closed loop: the stall holds at most the two connections that were open, so it is
        // two slow samples among 200 and p90 does not see it.
        let closed = plan(stalling_server(), Mode::Closed { conns: 2 }, Limit::Count(200));
        let (t, _, _, _) = run(&closed);
        assert_eq!(t.ok, 200);
        assert!(t.latency.percentile(90.0) < 50_000, "closed p90={}", t.latency.percentile(90.0));
    }
}
