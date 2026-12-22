//! `loadgen limits` and `loadgen kernel`: the operating system's side of a load test.
//!
//! The server closes every connection after one response, so a load test opens a new TCP
//! connection per request. At that rate the kernel (its queues, its port range, its table of
//! tracked connections) can become the bottleneck before the server does. This file
//!
//! - reads the limits a run depends on and says whether they are high enough (`limits`), and
//! - reads the kernel's own drop and retransmission counters (`kernel`), which `run` reads
//!   before and after the load to prove that none of those limits was hit.
//!
//! Everything is read from `/proc` as text. Nothing here changes a setting: raising a limit is
//! a step for the owner, by hand, described in `docs/OS_LIMITS.md`. On a machine without these
//! files (not Linux, a restricted container) every value is `na` and nothing fails.

/// The whole file without surrounding white space, or `None` when it cannot be read.
fn read_trimmed(path: &str) -> Option<String> {
    std::fs::read_to_string(path).ok().map(|s| s.trim().to_string())
}

/// A file that holds one whole number, such as `/proc/sys/net/core/somaxconn`.
fn read_number(path: &str) -> Option<u64> {
    read_trimmed(path)?.parse().ok()
}

/// `/proc/net/netstat` and `/proc/net/snmp` consist of pairs of lines: a line of names and a line
/// of values, both starting with the table name and a colon (`TcpExt:`, `Tcp:`). Finds the first
/// pair with `prefix` and pairs each name with its value. A value that is not a non-negative whole
/// number (`MaxConn` in `Tcp:` is `-1`) is left out with its name.
pub fn two_line_table(text: &str, prefix: &str) -> Vec<(String, u64)> {
    let mut lines = text.lines();
    while let Some(line) = lines.next() {
        if !line.starts_with(prefix) {
            continue;
        }
        let Some(values) = lines.next() else { break };
        if !values.starts_with(prefix) {
            break;
        }
        // `skip(1)` drops the table name itself from both lines.
        return line
            .split_whitespace()
            .skip(1)
            .zip(values.split_whitespace().skip(1))
            .filter_map(|(name, value)| Some((name.to_string(), value.parse().ok()?)))
            .collect();
    }
    Vec::new()
}

/// The value of `name` in a table read by `two_line_table`.
fn field(table: &[(String, u64)], name: &str) -> Option<u64> {
    table.iter().find(|(n, _)| n == name).map(|(_, v)| *v)
}

/// The number after `name` on the line `TCP: inuse 58 orphan 0 tw 2270 alloc 60 mem 1101` of
/// `/proc/net/sockstat`.
fn sockstat_tcp(text: &str, name: &str) -> Option<u64> {
    let line = text.lines().find(|l| l.starts_with("TCP:"))?;
    let words: Vec<&str> = line.split_whitespace().collect();
    let i = words.iter().position(|w| *w == name)?;
    words.get(i + 1)?.parse().ok()
}

/// The soft and hard limit from the line `Max open files  1048576  1048576  files` of
/// `/proc/self/limits`. `unlimited` is read as `u64::MAX`.
pub fn open_files_limit(text: &str) -> Option<(u64, u64)> {
    let line = text.lines().find(|l| l.starts_with("Max open files"))?;
    let mut words = line["Max open files".len()..].split_whitespace();
    let parse = |w: &str| if w == "unlimited" { Some(u64::MAX) } else { w.parse().ok() };
    let soft = parse(words.next()?)?;
    let hard = parse(words.next()?)?;
    Some((soft, hard))
}

/// One reading of the kernel's counters (or the difference of two readings). `None` is a value
/// that could not be read and prints as `na`.
#[derive(Default, Debug, Clone, PartialEq)]
pub struct Kernel {
    // `/proc/net/netstat`, table `TcpExt`.
    pub listen_overflows: Option<u64>,
    pub listen_drops: Option<u64>,
    pub reqq_drops: Option<u64>,
    pub reqq_cookies: Option<u64>,
    pub syn_retrans: Option<u64>,
    pub tw_overflow: Option<u64>,
    pub abort_mem: Option<u64>,
    // `/proc/net/snmp`, table `Tcp`.
    pub retrans_segs: Option<u64>,
    pub attempt_fails: Option<u64>,
    pub estab_resets: Option<u64>,
    pub out_rsts: Option<u64>,
    pub passive_opens: Option<u64>,
    pub active_opens: Option<u64>,
    // `/proc/net/sockstat`: gauges (how many right now), not counters.
    pub tw_now: Option<u64>,
    pub orphans_now: Option<u64>,
    /// Entries in the connection-tracking table: a gauge, so a difference can be negative
    /// (entries expire during the run). Signed for that reason.
    pub conntrack: Option<i64>,
}

/// `later - earlier` for a counter. A counter that went backwards was reset or wrapped; its
/// difference is unknown, and 0 is the value that never raises a false alarm.
fn counter_minus(later: Option<u64>, earlier: Option<u64>) -> Option<u64> {
    Some(later?.saturating_sub(earlier?))
}

/// A value for printing: the number, or `na`.
fn show(v: Option<u64>) -> String {
    v.map_or("na".to_string(), |v| v.to_string())
}

/// The same for the signed conntrack value.
fn show_signed(v: Option<i64>) -> String {
    v.map_or("na".to_string(), |v| v.to_string())
}

impl Kernel {
    /// Reads every counter now. The counters belong to the whole machine (strictly, the network
    /// namespace), so traffic from other programs is included.
    pub fn read() -> Kernel {
        let ext = read_trimmed("/proc/net/netstat").map(|t| two_line_table(&t, "TcpExt:")).unwrap_or_default();
        let tcp = read_trimmed("/proc/net/snmp").map(|t| two_line_table(&t, "Tcp:")).unwrap_or_default();
        let sock = read_trimmed("/proc/net/sockstat").unwrap_or_default();
        Kernel {
            listen_overflows: field(&ext, "ListenOverflows"),
            listen_drops: field(&ext, "ListenDrops"),
            reqq_drops: field(&ext, "TCPReqQFullDrop"),
            reqq_cookies: field(&ext, "TCPReqQFullDoCookies"),
            syn_retrans: field(&ext, "TCPSynRetrans"),
            tw_overflow: field(&ext, "TCPTimeWaitOverflow"),
            abort_mem: field(&ext, "TCPAbortOnMemory"),
            retrans_segs: field(&tcp, "RetransSegs"),
            attempt_fails: field(&tcp, "AttemptFails"),
            estab_resets: field(&tcp, "EstabResets"),
            out_rsts: field(&tcp, "OutRsts"),
            passive_opens: field(&tcp, "PassiveOpens"),
            active_opens: field(&tcp, "ActiveOpens"),
            tw_now: sockstat_tcp(&sock, "tw"),
            orphans_now: sockstat_tcp(&sock, "orphan"),
            conntrack: read_trimmed("/proc/sys/net/netfilter/nf_conntrack_count").and_then(|t| t.parse().ok()),
        }
    }

    /// What changed between `earlier` and `self`. Counters never go below 0; the conntrack gauge may.
    pub fn minus(&self, earlier: &Kernel) -> Kernel {
        Kernel {
            listen_overflows: counter_minus(self.listen_overflows, earlier.listen_overflows),
            listen_drops: counter_minus(self.listen_drops, earlier.listen_drops),
            reqq_drops: counter_minus(self.reqq_drops, earlier.reqq_drops),
            reqq_cookies: counter_minus(self.reqq_cookies, earlier.reqq_cookies),
            syn_retrans: counter_minus(self.syn_retrans, earlier.syn_retrans),
            tw_overflow: counter_minus(self.tw_overflow, earlier.tw_overflow),
            abort_mem: counter_minus(self.abort_mem, earlier.abort_mem),
            retrans_segs: counter_minus(self.retrans_segs, earlier.retrans_segs),
            attempt_fails: counter_minus(self.attempt_fails, earlier.attempt_fails),
            estab_resets: counter_minus(self.estab_resets, earlier.estab_resets),
            out_rsts: counter_minus(self.out_rsts, earlier.out_rsts),
            passive_opens: counter_minus(self.passive_opens, earlier.passive_opens),
            active_opens: counter_minus(self.active_opens, earlier.active_opens),
            // The two sockstat gauges are not part of the run's result line; a difference that
            // would be negative is shown as 0 like a counter.
            tw_now: counter_minus(self.tw_now, earlier.tw_now),
            orphans_now: counter_minus(self.orphans_now, earlier.orphans_now),
            conntrack: self.conntrack.zip(earlier.conntrack).map(|(later, earlier)| later - earlier),
        }
    }

    /// The line of `loadgen kernel`: absolute values, for a script that subtracts two readings.
    pub fn absolute_line(&self) -> String {
        format!(
            "kernel listen_overflows={} listen_drops={} reqq_drops={} reqq_cookies={} syn_retrans={} \
             retrans_segs={} tw_overflow={} abort_mem={} attempt_fails={} estab_resets={} out_rsts={} \
             passive_opens={} active_opens={} tw_now={} orphans_now={} conntrack={}",
            show(self.listen_overflows),
            show(self.listen_drops),
            show(self.reqq_drops),
            show(self.reqq_cookies),
            show(self.syn_retrans),
            show(self.retrans_segs),
            show(self.tw_overflow),
            show(self.abort_mem),
            show(self.attempt_fails),
            show(self.estab_resets),
            show(self.out_rsts),
            show(self.passive_opens),
            show(self.active_opens),
            show(self.tw_now),
            show(self.orphans_now),
            show_signed(self.conntrack),
        )
    }

    /// The `k_` fields of the run's result line, for a difference made by `minus`.
    pub fn delta_fields(&self) -> String {
        format!(
            "k_listen_overflows={} k_listen_drops={} k_reqq_drops={} k_reqq_cookies={} k_syn_retrans={} \
             k_retrans_segs={} k_tw_overflow={} k_abort_mem={} k_attempt_fails={} k_estab_resets={} \
             k_out_rsts={} k_passive_opens={} k_conntrack={}",
            show(self.listen_overflows),
            show(self.listen_drops),
            show(self.reqq_drops),
            show(self.reqq_cookies),
            show(self.syn_retrans),
            show(self.retrans_segs),
            show(self.tw_overflow),
            show(self.abort_mem),
            show(self.attempt_fails),
            show(self.estab_resets),
            show(self.out_rsts),
            show(self.passive_opens),
            show_signed(self.conntrack),
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Verdict {
    Ok,
    /// Worth knowing, not a problem by itself.
    Note,
    /// The run can proceed, but this limit may shape the result.
    Warn,
    /// The run as planned would hit this limit.
    Fail,
}

impl Verdict {
    fn word(self) -> &'static str {
        match self {
            Verdict::Ok => "ok",
            Verdict::Note => "note",
            Verdict::Warn => "warn",
            Verdict::Fail => "fail",
        }
    }
}

/// The rules of `docs/OS_LIMITS.md` in one table. `value` is the limit named by `key` (for
/// `port_range` the number of ports, for `conntrack_max` the table size); `conns` is the number
/// of connections that will be in flight, `rate` the request rate (0: not given), `ports` the
/// size of the local port range. Returns the verdict and a short reason (empty for `ok`).
/// A value that could not be read is a `note`: it never fails a run on its own.
pub fn verdict(key: &str, value: Option<u64>, conns: u64, rate: u64, ports: Option<u64>) -> (Verdict, &'static str) {
    let Some(v) = value else { return (Verdict::Note, "") };
    match key {
        // One descriptor per connection in flight, plus some for the program itself.
        "nofile_soft" if v < conns.saturating_add(64) => {
            (Verdict::Fail, "below conns + 64: raise it with ulimit -n in the generator's shell")
        }
        // Each connection in flight from one client address needs its own port.
        "port_range" if v < conns.saturating_mul(2) => (Verdict::Fail, "fewer than 2 ports per connection in flight"),
        "port_range" if v < 20_000 => (Verdict::Warn, "fewer than 20000 local ports"),
        "somaxconn" if v < 1024 => (Verdict::Warn, "every listen queue is capped below 1024"),
        "tcp_max_syn_backlog" if v < 1024 => (Verdict::Warn, "fewer than 1024 half-open connections"),
        "tcp_syncookies" if v == 1 => (Verdict::Note, "an overflowing SYN queue is hidden by cookies; watch k_reqq_cookies"),
        "tcp_abort_on_overflow" if v == 1 => {
            (Verdict::Warn, "an overflowing accept queue resets connections instead of delaying them")
        }
        // TIME_WAIT entries live 60 s, so a rate R leaves up to R * 60 of them; beyond the limit
        // the kernel just drops the entry (k_tw_overflow), which is harmless.
        "tcp_max_tw_buckets" if rate.saturating_mul(60) > v && ports.is_some_and(|p| p > v) => {
            (Verdict::Note, "expect k_tw_overflow above 0, which is harmless")
        }
        "tcp_max_orphans" if v < conns => (Verdict::Warn, "fewer than conns: closed connections may be reset (k_abort_mem)"),
        "conntrack_max" if ports.is_some_and(|p| v < p) => {
            (Verdict::Fail, "the connection-tracking table is smaller than the port range")
        }
        "conntrack_max" => {
            (Verdict::Warn, "connection tracking is active: every connection costs a table entry for up to 120 s")
        }
        _ => (Verdict::Ok, ""),
    }
}

/// `loadgen limits`: prints one line per limit and a summary. Returns false if any limit fails.
pub fn report(conns: u64, rate: u64) -> bool {
    let mut fails = 0;
    let mut warns = 0;
    // Prints `limit <shown> <verdict>[ <reason>]` and counts the verdict.
    let mut line = |shown: String, (v, reason): (Verdict, &'static str)| {
        match v {
            Verdict::Fail => fails += 1,
            Verdict::Warn => warns += 1,
            _ => {}
        }
        if reason.is_empty() {
            println!("limit {shown} {}", v.word());
        } else {
            println!("limit {shown} {} {reason}", v.word());
        }
    };

    let (soft, hard) = match read_trimmed("/proc/self/limits").and_then(|t| open_files_limit(&t)) {
        Some((s, h)) => (Some(s), Some(h)),
        None => (None, None),
    };
    let unlimited = |v: Option<u64>| if v == Some(u64::MAX) { "unlimited".to_string() } else { show(v) };
    line(format!("nofile_soft={}", unlimited(soft)), verdict("nofile_soft", soft, conns, rate, None));
    line(format!("nofile_hard={}", unlimited(hard)), verdict("nofile_hard", hard, conns, rate, None));

    // `ip_local_port_range` holds two numbers, the first and the last port, separated by a tab.
    let range: Option<(u64, u64)> = read_trimmed("/proc/sys/net/ipv4/ip_local_port_range").and_then(|t| {
        let mut w = t.split_whitespace();
        Some((w.next()?.parse().ok()?, w.next()?.parse().ok()?))
    });
    let ports = range.map(|(low, high)| (high + 1).saturating_sub(low));
    let shown = match range {
        Some((low, high)) => format!("port_range={low}-{high} ports={}", show(ports)),
        None => "port_range=na".to_string(),
    };
    line(shown, verdict("port_range", ports, conns, rate, ports));

    let somaxconn = read_number("/proc/sys/net/core/somaxconn");
    line(format!("somaxconn={}", show(somaxconn)), verdict("somaxconn", somaxconn, conns, rate, ports));
    for key in [
        "tcp_max_syn_backlog",
        "tcp_syncookies",
        "tcp_abort_on_overflow",
        "tcp_tw_reuse",
        "tcp_timestamps",
        "tcp_max_tw_buckets",
        "tcp_max_orphans",
    ] {
        let v = read_number(&format!("/proc/sys/net/ipv4/{key}"));
        line(format!("{key}={}", show(v)), verdict(key, v, conns, rate, ports));
    }

    // Three numbers in pages (low, pressure, high); informative only.
    match read_trimmed("/proc/sys/net/ipv4/tcp_mem") {
        Some(t) => line(format!("tcp_mem={}", t.split_whitespace().collect::<Vec<_>>().join(",")), (Verdict::Ok, "")),
        None => line("tcp_mem=na".to_string(), (Verdict::Note, "")),
    }

    // Without the connection-tracking module the file does not exist and there is no line.
    if let Some(max) = read_number("/proc/sys/net/netfilter/nf_conntrack_max") {
        let count = read_number("/proc/sys/net/netfilter/nf_conntrack_count");
        line(
            format!("conntrack_max={max} conntrack_count={}", show(count)),
            verdict("conntrack_max", Some(max), conns, rate, ports),
        );
    }

    println!("limits fail={fails} warn={warns}");
    fails == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_two_line_table() {
        let text = "TcpExt: SyncookiesSent ListenOverflows ListenDrops TCPSynRetrans\n\
                    TcpExt: 0 3 4 28134\n\
                    IpExt: InNoRoutes InTruncatedPkts\n\
                    IpExt: 0 0\n";
        let t = two_line_table(text, "TcpExt:");
        assert_eq!(t.len(), 4);
        assert_eq!(field(&t, "ListenOverflows"), Some(3));
        assert_eq!(field(&t, "ListenDrops"), Some(4));
        assert_eq!(field(&t, "TCPSynRetrans"), Some(28134));
        assert_eq!(field(&t, "InNoRoutes"), None);
        // `Tcp:` is not a prefix match for `TcpExt:` once the colon is included; `MaxConn -1`
        // is left out; values above 32 bits are kept.
        let snmp = "Tcp: RtoAlgorithm MaxConn ActiveOpens\nTcp: 1 -1 5000000000\n";
        assert_eq!(two_line_table(text, "Tcp:"), Vec::new());
        let t = two_line_table(snmp, "Tcp:");
        assert_eq!(field(&t, "MaxConn"), None);
        assert_eq!(field(&t, "ActiveOpens"), Some(5_000_000_000));
        assert_eq!(sockstat_tcp("sockets: used 1\nTCP: inuse 58 orphan 2 tw 2270 alloc 60 mem 1101\n", "tw"), Some(2270));
    }

    #[test]
    fn parses_the_open_files_limit() {
        let text = "Limit                     Soft Limit           Hard Limit           Units\n\
                    Max processes             55001                55001                processes\n\
                    Max open files            1024                 524288               files\n";
        assert_eq!(open_files_limit(text), Some((1024, 524288)));
        let text = "Max open files            unlimited            unlimited            files\n";
        assert_eq!(open_files_limit(text), Some((u64::MAX, u64::MAX)));
        assert_eq!(open_files_limit("Max processes 1 1 processes\n"), None);
    }

    #[test]
    fn missing_file_gives_na() {
        assert_eq!(read_trimmed("/nonexistent/loadgen-test"), None);
        assert_eq!(read_number("/nonexistent/loadgen-test"), None);
        let k = Kernel::default();
        assert!(k.absolute_line().starts_with("kernel listen_overflows=na listen_drops=na "));
        assert!(k.absolute_line().ends_with(" conntrack=na"));
        assert_eq!(k.minus(&Kernel::default()), Kernel::default());
        assert_eq!(verdict("somaxconn", None, 256, 0, None), (Verdict::Note, ""));
    }

    #[test]
    fn verdict_rules() {
        let v = |key, value, conns, rate, ports| verdict(key, Some(value), conns, rate, ports).0;
        // nofile: fail below conns + 64; the hard limit is informative.
        assert_eq!(v("nofile_soft", 319, 256, 0, None), Verdict::Fail);
        assert_eq!(v("nofile_soft", 320, 256, 0, None), Verdict::Ok);
        assert_eq!(v("nofile_hard", 1, 256, 0, None), Verdict::Ok);
        // port_range: fail below 2 * conns, warn below 20,000.
        assert_eq!(v("port_range", 28232, 20000, 0, Some(28232)), Verdict::Fail);
        assert_eq!(v("port_range", 10000, 256, 0, Some(10000)), Verdict::Warn);
        assert_eq!(v("port_range", 28232, 256, 0, Some(28232)), Verdict::Ok);
        // somaxconn and tcp_max_syn_backlog: warn below 1024.
        assert_eq!(v("somaxconn", 1023, 256, 0, None), Verdict::Warn);
        assert_eq!(v("somaxconn", 4096, 256, 0, None), Verdict::Ok);
        assert_eq!(v("tcp_max_syn_backlog", 512, 256, 0, None), Verdict::Warn);
        assert_eq!(v("tcp_max_syn_backlog", 1024, 256, 0, None), Verdict::Ok);
        // tcp_syncookies: note when 1.
        assert_eq!(v("tcp_syncookies", 1, 256, 0, None), Verdict::Note);
        assert_eq!(v("tcp_syncookies", 0, 256, 0, None), Verdict::Ok);
        // tcp_abort_on_overflow: warn when 1.
        assert_eq!(v("tcp_abort_on_overflow", 1, 256, 0, None), Verdict::Warn);
        assert_eq!(v("tcp_abort_on_overflow", 0, 256, 0, None), Verdict::Ok);
        // tcp_tw_reuse, tcp_timestamps: informative.
        assert_eq!(v("tcp_tw_reuse", 2, 256, 0, None), Verdict::Ok);
        assert_eq!(v("tcp_timestamps", 1, 256, 0, None), Verdict::Ok);
        // tcp_max_tw_buckets: note when rate * 60 and the port count both exceed it.
        assert_eq!(v("tcp_max_tw_buckets", 65536, 256, 2000, Some(28232)), Verdict::Ok);
        assert_eq!(v("tcp_max_tw_buckets", 4096, 256, 2000, Some(28232)), Verdict::Note);
        assert_eq!(v("tcp_max_tw_buckets", 65536, 256, 0, Some(64512)), Verdict::Ok);
        // tcp_max_orphans: warn below conns.
        assert_eq!(v("tcp_max_orphans", 4096, 5000, 0, None), Verdict::Warn);
        assert_eq!(v("tcp_max_orphans", 65536, 5000, 0, None), Verdict::Ok);
        // tcp_mem: informative.
        assert_eq!(v("tcp_mem", 1, 256, 0, None), Verdict::Ok);
        // conntrack: warn when present, fail when smaller than the port range.
        assert_eq!(v("conntrack_max", 262144, 256, 0, Some(28232)), Verdict::Warn);
        assert_eq!(v("conntrack_max", 16384, 256, 0, Some(28232)), Verdict::Fail);
    }

    #[test]
    fn os_limited_when_the_accept_queue_overflowed() {
        let mut k = Kernel { passive_opens: Some(200), out_rsts: Some(12), conntrack: Some(-5), ..Kernel::default() };
        assert!(!crate::run::os_limited(&k, 0));
        assert!(crate::run::os_limited(&k, 1));
        k.listen_overflows = Some(1);
        assert!(crate::run::os_limited(&k, 0));
    }

    #[test]
    fn a_counter_that_went_backwards_reports_zero() {
        let earlier = Kernel { syn_retrans: Some(100), passive_opens: Some(10), conntrack: Some(3000), ..Kernel::default() };
        let later = Kernel { syn_retrans: Some(5), passive_opens: Some(210), conntrack: Some(2900), ..Kernel::default() };
        let d = later.minus(&earlier);
        assert_eq!(d.syn_retrans, Some(0));
        assert_eq!(d.passive_opens, Some(200));
        // The conntrack gauge can go down: printed signed.
        assert_eq!(d.conntrack, Some(-100));
        assert!(d.delta_fields().ends_with(" k_passive_opens=200 k_conntrack=-100"));
    }
}
