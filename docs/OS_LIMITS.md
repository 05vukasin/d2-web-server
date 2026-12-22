# Operating-system limits under load

The server closes every connection after one response, so a load test opens a new TCP connection
per request: 100,000 connections per second at the rates in `docs/BASELINE.md`. At that rate the
kernel can become the bottleneck before the server does, and without evidence a slow run is
blamed on the wrong thing. A run must therefore state the limits it ran under and prove that none
of them was hit. `loadgen limits` reads the limits, `loadgen kernel` reads the counters, and every
`loadgen run` reports how the counters moved and sets `os_limited` (see `docs/LOADGEN.md`).

The tool only reads. Nothing on this page is done automatically; changing a limit is a step for
the owner, by hand (section 3).

## 1. The limits on the development laptop

Measured on 2026-12-22:

| Limit | Value | Why it matters |
|---|---|---|
| open files, soft and hard | 1,048,576 | one per connection in flight, on each side |
| `net.ipv4.ip_local_port_range` | 32768 to 60999, 28,232 ports | each connection from one client address needs its own port |
| `net.core.somaxconn` | 4096 | upper bound of any listen queue |
| listen queue the server asks for | 128 | Rust's standard library passes 128 to `listen` (read in the source of std 1.100.1); the kernel uses the smaller of the two |
| `net.ipv4.tcp_max_syn_backlog` | 1024 | half-open connections |
| `net.ipv4.tcp_syncookies` | 1 | hides an overflowing SYN queue behind cookies |
| `net.ipv4.tcp_abort_on_overflow` | 0 | an overflowing accept queue drops silently; the client retries after 1 second |
| `net.ipv4.tcp_tw_reuse` | 2 (loopback only) | |
| `net.ipv4.tcp_max_tw_buckets` | 65,536 | closed connections waiting out TIME_WAIT |
| `net.ipv4.tcp_max_orphans` | 65,536 | connections the program has closed while the kernel still delivers data |
| connection tracking | loaded, `nf_conntrack_max` 262,144 | see below |

Three things were found by experiment (3,000 sequential connections to a local test listener,
74-byte answer):

1. **Each connection used a new port** (3,000 distinct ports) and left **one TIME_WAIT socket**
   behind (the count in `/proc/net/sockstat` went from 1 to 3,001). The side that closes first
   keeps the TIME_WAIT entry, and here that is the server. The client's port is free at once, and
   when the port range wraps around, a new SYN for a tuple that is still in TIME_WAIT on the
   server is accepted because its sequence number and timestamp are newer. So the port range
   limits the number of connections **in flight**, not the rate.
2. **Connection tracking is active on loopback.** The laptop has Docker's firewall rules loaded;
   the conntrack entry count rose by about 2,860 for those 3,000 connections and stayed there
   (entries of closed connections live for 120 seconds). Every benchmark connection therefore
   pays for creating a tracking entry. This is a plausible part of the unexplained 70,000 versus
   117,000.
3. **A dropped SYN costs exactly one second.** When the accept queue is full, the kernel drops the
   handshake and the client retransmits after 1 s. In a latency histogram this shows as a cluster
   at 1,000 ms that has nothing to do with the server's code.

## 2. How each limit shows up in a result

| Limit hit | What the result line shows |
|---|---|
| accept queue overflow (listen queue of 128, capped by `somaxconn`) | `k_listen_overflows` and `k_listen_drops` above 0, `k_syn_retrans` above 0, a cluster of latencies at 1,000 ms (`p99_us` or `max_us` near 1,000,000), `os_limited=1` |
| SYN queue overflow (`tcp_max_syn_backlog`) | `k_reqq_drops` above 0, or `k_reqq_cookies` above 0 while `tcp_syncookies=1` hides it; `os_limited=1` |
| local ports of the generator | `err_ports` above 0, `os_limited=1` |
| open files (`ulimit -n`) | `err_other` on the generator (the connect fails with "too many open files"); `loadgen limits --conns N` says `fail` beforehand |
| orphans (`tcp_max_orphans`) | `k_abort_mem` above 0 and resets seen by slow clients; `os_limited=1` |
| TIME_WAIT table (`tcp_max_tw_buckets`) | `k_tw_overflow` above 0; harmless, the kernel just forgets the entry early |
| connection tracking | `k_conntrack` grows by about one per connection, up to the size of the port range, and the entries stay for 120 s; slower connects without any error |

A result with `os_limited=1` describes the operating system, not the server. The counters are
machine-wide, so another program's traffic can also move them; repeat the run before drawing a
conclusion.

## 3. Steps for the owner

Nothing here is done automatically. Every command is temporary until reboot and has an undo line.

```
# more ports for the generator (only if err_ports appears)
sudo sysctl -w net.ipv4.ip_local_port_range="1024 65535"
# undo
sudo sysctl -w net.ipv4.ip_local_port_range="32768 60999"

# longer queues (matters only once the server asks for a queue above 128: topic event-loop)
sudo sysctl -w net.core.somaxconn=65535 net.ipv4.tcp_max_syn_backlog=8192
# undo
sudo sysctl -w net.core.somaxconn=4096 net.ipv4.tcp_max_syn_backlog=1024

# exempt loopback from connection tracking while benchmarking
sudo nft add table inet d2bench
sudo nft add chain inet d2bench pre '{ type filter hook prerouting priority raw; }'
sudo nft add chain inet d2bench out '{ type filter hook output priority raw; }'
sudo nft add rule inet d2bench pre iif lo notrack
sudo nft add rule inet d2bench out oif lo notrack
# undo
sudo nft delete table inet d2bench
```

Caveats for the last block:

- While it is active, ports that Docker publishes on `127.0.0.1` may stop answering, so remove it
  (the undo line) after the benchmarking session.
- Its effect on throughput is unknown until measured. The benchmark method of #116 has an A/A
  comparison for exactly this kind of question: measure with and without it, one run at a time.

## 4. On the reference machine

The same list is to be read on the virtual machine with `loadgen limits`. On a 1 GB machine
`tcp_max_tw_buckets` and `tcp_max_orphans` are expected to be about 4,096 (estimate: both scale
with memory, and the 14 GB laptop has 65,536).

`tcp_max_orphans` is a real limit for this server: it closes right after writing, so every
response still travelling to a slow client is an orphan, and when there are too many the kernel
resets them (`k_abort_mem`).
