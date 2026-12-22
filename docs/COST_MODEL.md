# Cost model of one visitor

> **Read this first.** The CPU and memory limits below are **illustrative**: the CPU cost per
> request (`cpu_us_*`) and the program's memory per open connection (`user_bytes_per_conn`) are
> placeholders until #116 and #115 measure them, and the kernel's memory per connection is an
> estimate until topic `deployment` measures it on the reference machine. The **bandwidth limit
> does not depend on any of them**: it uses measured response sizes, measured header sizes and an
> assumed link speed.

`docs/PLANNING.md` asks to count what one visitor costs in bytes, requests, CPU time and memory,
and to compare each measured number with a theoretical bound. This document is that count. The
inputs are in [`cost_inputs.tsv`](cost_inputs.tsv), the arithmetic is in
[`scripts/capacity.py`](../scripts/capacity.py), and the measured starting point it cites is
[`BASELINE.md`](BASELINE.md).

Every number in this document carries one of five kinds, the same as the `kind` column of the table:

- **measured**: observed on the development laptop or counted in the code;
- **estimate**: reasoned, not counted;
- **assumption**: a choice about the world (link speed, how long a tab stays open) that the owner may change;
- **bound**: fixed by a standard, the kernel or the hardware;
- **placeholder**: a number that stands in until a named task measures it.

Results computed from inputs are marked **computed**, and inherit the weakest kind among their inputs.

## 1. The visitor

A visit is one page load and the questions that follow while the tab stays open. The inputs below
were measured in a real browser by #43 (docs/STATE-PROTOCOL.md, "Measured"); the values they
replaced are named in the source column.

1. `GET /`, the page with the state inside it: 20,108 bytes on the wire as the response, gzip, with
   every place taken (measured). The state needs no second request any more (`visit_requests` 1;
   it was `GET /api/state`, 2,782 bytes).
2. "Anything new since version N?", `GET /s/<N>`, on a schedule that backs off from 15 s to 300 s
   while nothing changes (#40): 4 questions in the first 5 minutes after loading (measured), so
   one every 75 s on average over such a visit. When nothing changed the answer is 60 bytes
   (measured). The browser's request is 457 bytes (measured), larger than the answer.

With a visit of 5 minutes (assumption) and every tab visible (assumption, the worst case), that is
4 questions, so 5 requests per visit (computed; 22 with the inputs of docs/BASELINE.md).

### Inputs

| Symbol | Value | Unit | Kind | Source |
|---|---:|---|---|---|
| `visit_requests` | 1 | requests | measured | GET / alone, the state inside it (front sync part B, #71); 2 in docs/BASELINE.md (page + state) |
| `visit_minutes` | 5 | minutes | assumption | how long a tab stays open and visible; the owner may change it |
| `poll_period_s` | 75 | s | measured | 300 s / 4 questions in the first 5 minutes from loading (front cost asks_5min, jitter 1.0, #40); valid for visit_minutes = 5 only; 15 in docs/BASELINE.md |
| `visible_share` | 1.0 | ratio | assumption | worst case: every open tab is visible and polls |
| `req_bytes` | 457 | bytes | measured | one question as Chromium 153 sent it, Host of 15 characters (front cost ask_req_bytes); GET / is 635 (page_req_bytes); was an estimate of 450 |
| `page_resp_bytes` | 20108 | bytes | measured | GET / gzip at full state, the server's answer to Chromium's own request (front cost page_resp_full, src of a1f296e); 35,277 uncompressed in docs/BASELINE.md |
| `state_resp_bytes` | 2782 | bytes | measured | 2,646 (docs/BASELINE.md) + 136 of head since #99 (158 before), all places taken |
| `poll_resp_bytes` | 60 | bytes | measured | the whole 304, and the 204 of GET /s/<current> (#99; 74 in docs/BASELINE.md) |
| `packets_fixed` | 10 | packets | measured | loopback, 2,000 exchanges, 2026-12-22 |
| `tcpip_header_bytes` | 52 | bytes | measured | 20 IPv4 + 20 TCP + 12 timestamp option |
| `syn_extra_bytes` | 16 | bytes | measured | the two SYN packets carry 8 more option bytes each |
| `mss_payload` | 1448 | bytes | bound | 1,500 MTU - 20 - 20 - 12 |
| `initcwnd_segments` | 10 | segments | bound | RFC 6928, Linux default |
| `link_mbit_down` | 100 | Mbit/s | assumption | topic deployment replaces it |
| `link_mbit_up` | 100 | Mbit/s | assumption | topic deployment replaces it |
| `rtt_ms` | 40 | ms | assumption | visitor to server |
| `client_kbit` | 1000 | kbit/s | assumption | a slow visitor; sets how long a response stays in the kernel |
| `cpu_us_page` | 40 | microseconds | placeholder | srv_cpu_us of cost-page (#116) |
| `cpu_us_state` | 40 | microseconds | placeholder | srv_cpu_us of cost-state (#116) |
| `cpu_us_poll` | 40 | microseconds | placeholder | srv_cpu_us of cost-poll (#116) |
| `cpu_floor_us` | 0 | microseconds | placeholder | the reference server of #118 |
| `cpu_target_util` | 0.7 | ratio | assumption | keep 30 % of the CPU free so that queues stay short |
| `ram_mb` | 1024 | MB | bound | the reference machine |
| `os_reserved_mb` | 250 | MB | estimate | kernel, system services, tunnel; topic deployment measures |
| `rss_idle_kb` | 3000 | kB | measured | docs/BASELINE.md |
| `kernel_bytes_per_conn` | 4000 | bytes | estimate | socket structures of one connection |
| `user_bytes_per_conn` | 0 | bytes | placeholder | anon_bytes_per_open_conn of #115 |
| `tw_bytes` | 300 | bytes | estimate | one TIME_WAIT entry |
| `tw_seconds` | 60 | s | bound | fixed in Linux |
| `max_tw_buckets` | 4096 | sockets | estimate | 1 GB machine; the 14 GB laptop has 65,536 (measured) |
| `max_orphans` | 4096 | sockets | estimate | 1 GB machine; the laptop has 65,536 (measured) |

### Changing an input

- A "what if" question needs no edit: `python3 scripts/capacity.py --set link_mbit_down=1000`
  (any number of `--set symbol=value`). An unknown symbol is an error (exit status 2).
- A pull request that **measures** an input changes the value, the kind (to `measured`) and the
  source of that symbol's line in `docs/cost_inputs.tsv`, and replaces section 3 below with the
  new output of `python3 scripts/capacity.py`. The table has one line per symbol, so two topics
  rarely touch the same line.
- A pull request that **reduces** a cost (a smaller page, fewer polls) does the same with the line
  it changed; the binding resource in the new report says what to optimise next.
- The expected values of `--selftest` are pinned to the table as first written; when you change
  the table, the self-test still checks the formulas against those original inputs.

## 2. The formulas

`r` is the size of one response in bytes, headers included. Each formula is a one-line function of
the same name in `scripts/capacity.py`.

| Formula | Why |
|---|---|
| `segments(r) = max(1, ceil(r / mss_payload))` | A response is cut into segments of at most 1,448 payload bytes (bound: 1,500 MTU minus IPv4, TCP and timestamp headers). |
| `down(r) = r + tcpip_header_bytes * (5 + segments(r) - 1) + syn_extra_bytes / 2` | Towards the visitor: the response, plus 52 header bytes on each of the server's five packets of a small exchange (SYN-ACK, ACK of the request, response, FIN, last ACK) and on every further data segment, plus the SYN-ACK's extra options. |
| `up(r) = req_bytes + tcpip_header_bytes * (5 + (segments(r) - 1) / 2) + syn_extra_bytes / 2` | Towards the server: the browser's request, the client's five packets (SYN, ACK, request, ACK of the response, FIN), half an ACK per further segment (a receiver acknowledges every second segment), the SYN's extra options. A float: round only when printing. |
| `packets(r) = packets_fixed + (segments(r) - 1) * 1.5` | Ten packets for a small exchange (measured), one more down and half more up per further segment. |
| `polls = visit_minutes * 60 * visible_share / poll_period_s` | One poll per period while the tab is visible. |
| `kinds = page x 1, state x 1 (only if visit_requests >= 2), poll x polls` | What one visit asks for. |
| `visit_down`, `visit_up` = sum over kinds of `count * down(r)`, `count * up(r)` | Bytes of one visit in each direction. |
| `visit_cpu_s` = sum over kinds of `count * cpu_us / 1e6` | Server CPU seconds of one visit. |
| `visit_reqs` = sum of counts | Requests of one visit. |
| `T(r) = 2 * rtt_ms / 1000 + r * 8 / (client_kbit * 1000)` | Seconds a connection lives on the server: one round trip for the handshake, one for request and response, plus the time the response needs to drain to a slow client. |
| `in_flight` = sum over kinds of `count * T(r)` | Connections open on the server per (visit per second), by Little's law: number present = arrival rate x time each stays. |
| `mem_per_rate = in_flight * (kernel_bytes_per_conn + user_bytes_per_conn) + sum of count * T(r) * r / 2` | Memory per (visit per second): the socket structures of each open connection, plus the response still in the kernel, on average half of it while it drains. |
| `mem_avail = (ram_mb - os_reserved_mb) * 2^20 - rss_idle_kb * 1024 - max_tw_buckets * tw_bytes` | What is left for connections after the system, the idle server, and a full TIME_WAIT table. |
| `limit_down = link_mbit_down * 1e6 / 8 / visit_down` | The downstream link divided by the bytes of one visit. |
| `limit_up = link_mbit_up * 1e6 / 8 / visit_up` | The same upstream. |
| `limit_cpu = cpu_target_util / visit_cpu_s` | The CPU share we allow divided by the CPU of one visit (one core). |
| `limit_memory = mem_avail / mem_per_rate` | Memory available divided by the memory one visit per second holds. |
| `limit_orphans = max_orphans / in_flight` | Connections the kernel may hold after the program closed them, divided by connections per visit per second (a pessimistic proxy: it assumes every connection in flight could become an orphan). |
| `rate` = the smallest of the five | The resource that runs out first ("binding") sets the capacity. |
| `visitors = rate * visit_minutes * 60` | Little's law again: visitors present at the same time. |
| `requests_s = rate * visit_reqs` | Requests per second at that rate. |

## 3. The current result

Output of `python3 scripts/capacity.py` with the table as committed (computed). The bandwidth
rows rest on measured sizes and an assumed 100 Mbit/s link; the CPU and memory rows rest on
placeholders and estimates, listed under Warnings, and are illustrative only.

```
$ python3 scripts/capacity.py
```

#### 1. One exchange (fresh connection)

| Kind | Response bytes | Segments | Bytes down | Bytes up | Packets |
|---|---:|---:|---:|---:|---:|
| page | 20,108 | 14 | 21,052.0 | 1,063.0 | 29.5 |
| poll | 60 | 1 | 328.0 | 725.0 | 10.0 |

#### 2. One visit (5 minutes, 4.0 polls)

| Requests | Bytes down | Bytes up | CPU microseconds |
|---:|---:|---:|---:|
| 5.0 | 22,364.0 | 3,963.0 | 200.0 |

#### 3. One minute of an open tab

| Requests | Bytes down | Bytes up | CPU microseconds | Memory held between polls |
|---:|---:|---:|---:|---:|
| 0.8 | 262.4 | 580.0 | 32.0 | 0 (no connection stays open) |

#### 4. Limits (new visits per second)

| Resource | Visits per second |
|---|---:|
| down | 558.9 (binding) |
| up | 3,154.2 |
| cpu | 3,500.0 |
| memory | 172,409.5 |
| orphans | 7,278.1 |

Binding resource: **down**, 558.9 new visits per second; 167,680 visitors present at the same time (Little's law: rate x 5 minutes); 2,795 requests per second.

Connections in flight per (visit per second): 0.5628; memory per (visit per second): 4,682 bytes; memory available: 807,297,024 bytes.

#### 5. Warnings

These inputs are not measurements; any limit that depends on them is illustrative:

- `cpu_us_page` = 40 (placeholder)
- `cpu_us_state` = 40 (placeholder)
- `cpu_us_poll` = 40 (placeholder)
- `cpu_floor_us` = 0 (placeholder)
- `os_reserved_mb` = 250 (estimate)
- `kernel_bytes_per_conn` = 4,000 (estimate)
- `user_bytes_per_conn` = 0 (placeholder)
- `tw_bytes` = 300 (estimate)
- `max_tw_buckets` = 4,096 (estimate)
- `max_orphans` = 4,096 (estimate)

What it says (computed): the downstream link still runs out first, now at about 559 new visits per
second on an assumed 100 Mbit/s (269 with the inputs of docs/BASELINE.md), about 168,000 visitors
present at once. Of the 22,364 bytes a visit moves towards the visitor, 21,052 (94 %) are the page;
the four questions are 1,312. The assumptions it rests on: a 100 Mbit/s link each way (the
reference machine's virtual link is not the limit; the public test's uplink is, and nobody has
measured it), a visit of 5 minutes, every tab visible, one fresh TCP connection per request over
IPv4 with timestamps and no loss, no cache in front of the server, and the question's 457 B for
every request (the page's own request is 635 B, so a visit sends 178 B more upstream than the
model says). With `--set link_mbit_down=1000 --set link_mbit_up=1000` the binding resource
becomes the CPU, whose inputs are placeholders (#116).

## 4. What "theoretical limit" means, per resource

### Three kinds of bound

They are not interchangeable, and every claim "we are within x % of the limit" must say which one it uses.

- A **counting bound** is the base-2 logarithm of the number of possible messages. No encoding can
  beat it, but it may assume knowledge the receiver lacks (for the state: the citizens database,
  which the browser does not have). It is then a floor that cannot be reached, not a target.
- The **order-0 entropy** of the bytes (`h0` in `scripts/bounds.py`) is a bound only for coders
  that treat every byte on its own. Real compressors use context and repetition and beat it: the
  page's order-0 bound is 24,838 bytes, brotli 11 makes it 12,389 (both measured with
  `scripts/bounds.py`).
- The **best known compressor** is not a bound in the mathematical sense, but it is the honest
  target for a general-purpose format: what a standard browser can decode today.

### The table

| Resource | Bound | How it is computed | Today | Owner |
|---|---|---|---|---|
| Round trips for the first view | 2 (bound): one for the TCP handshake, one for request and response | fixed by TCP; one more at a TLS edge | 2 for the page plus 1 more connection for the state (measured: two requests, `BASELINE.md`) | `page-delivery` |
| Bytes of the first response versus the initial congestion window | the whole response in the first flight: at most `initcwnd_segments * mss_payload` = 14,480 bytes (bound) | `rounds(S) = ceil(log2(S / 14480 + 1))` | 35,277 bytes (measured), 2 rounds (computed); headroom is negative | `page-delivery` |
| Size of the page | best known general compressor on the final document | `scripts/bounds.py`: 12,389 bytes, brotli 11 (measured) | 35,277 sent (measured), 2.85 times the bound (computed) | `page-delivery` |
| Size of the state | (a) counting bound: 90 runners x (22.95 + 1.58) bits = 276 bytes (bound, computed); (b) practical bound: 910 bytes with gzip -9 (measured, `BASELINE.md`) | counting, and `scripts/bounds.py` | 2,782 bytes (measured), 3.06 times (b) (computed) | `state-protocol` |
| Information in one poll | 0.0015 bits per poll (estimate: p(changed) about 1 in 10,000) | `-(p log2 p + (1-p) log2 (1-p))` | about 1,050 bytes on the wire (computed: 328 down + 718 up) | `state-protocol` |
| Bytes of one "nothing new" exchange on a fresh connection | 7 packets = 380 bytes of headers (bound, computed), plus the browser's request (about 450, estimate, not ours to choose), plus a status line and an empty line (29 bytes, bound) | counting packets | 536 + 450 + 60 (measured 10 packets; estimate; measured) | `http-core`, `event-loop` |
| Polls per visitor | zero once the state can no longer change; behind a cache with lifetime `t`, at most one request per `t` per cache node | `origin_rate <= nodes / t` | 4 per minute per open tab (measured period) | `state-protocol`, `deployment` |
| System calls per request | 4 (bound) with blocking calls on one thread: accept, read, write, close; a readiness loop adds its share of `epoll_wait` and one registration | counting | about 7 (estimate; #115 measures) | `http-core`, `event-loop` |
| Heap allocations per request | 0 (bound) on the prepared-response path | #113 | 30 to 40 (estimate) | `http-core` |
| CPU time per request | the kernel floor: a program that only accepts, reads once, writes a constant and closes, on the same machine | #118, scenario `floor-poll` (`cpu_floor_us`, placeholder) | not yet measured (`cpu_us_*` are placeholders) | `event-loop` |
| Memory for a visitor who is only looking | 0 bytes (bound): no connection is open between polls | by design (target design, decision 1) | 0, bound reached (by design) | |
| Bandwidth | `link / 8 / bytes per visit` | `capacity.py` | 269 visits per second on 100 Mbit/s (computed; link speed is an assumption) | all |

**Round trips.** A new TCP connection costs one round trip before the request can leave, and the
request and response cost one more; nothing over TCP does better than 2 (bound). Today a first
view opens a second connection for the state (measured), so the state arrives at least one round
trip later; embedding it in the page reaches the bound. A TLS edge adds at least one round trip
(TLS 1.3), which is the edge's cost, not the origin's.

**First flight.** A new connection may send `initcwnd_segments` = 10 segments (bound, RFC 6928)
before it waits for an acknowledgement, 14,480 bytes (computed). A response of `S` bytes needs
`ceil(log2(S / 14480 + 1))` rounds if the window doubles each round. The page today, 35,277 bytes
(measured), needs 2 rounds (computed); compressed with brotli (12,389 bytes, measured) it fits in one.

**Page size.** The target is the best general compressor a browser can decode; today that is
brotli 11, 12,389 bytes (measured with `scripts/bounds.py` on the joined page). We send 2.85 times
that (computed). The order-0 bound (24,838, measured) is shown only to make the point that it is
not a target: brotli already beats it by half.

**State size.** The counting bound (bound, computed): with runners identified as one of 8,112,577
citizens (measured, `BASELINE.md`) and one of three races, 90 runners need 90 x (22.95 + 1.58)
bits = 276 bytes. The browser does not have the citizens database, so this floor cannot be
reached. The practical bound is gzip -9 of today's list, 910 bytes (measured, `BASELINE.md`); we
send 2,782 (measured), 3.06 times that (computed).

**Information in one poll.** With a few hundred changes (estimate) against millions of polls
(estimate), the probability that a poll finds a change is about 1 in 10,000 (estimate), and the
binary entropy of its answer is about 0.0015 bits (computed). We spend about 1,050 bytes on the
wire per poll (computed). No encoding of the answer can close that gap: only asking less often, or
being told instead of asking, can.

**One "nothing new" exchange.** A fresh connection with nothing new to say needs at least 7
packets (bound: SYN, SYN-ACK, ACK, request, response with FIN, FIN-ACK, ACK), 7 x 52 + 16 = 380
bytes of headers (computed). The browser's request, about 450 bytes (estimate), is not ours to
choose. The smallest HTTP answer is a status line and an empty line, 29 bytes (bound). Today the
exchange is 10 packets (measured) with 536 bytes of TCP and IP headers (computed), 450 of request
(estimate) and 60 of answer (measured; 74 before #99).

**Polls per visitor.** The bound is zero once the state can no longer change (registration
closed). Behind a cache with lifetime `t`, the origin sees at most one request per `t` per cache
node, however many visitors there are (bound). Today each open tab asks 4 times a minute (computed
from the measured 15-second period).

**System calls per request.** With blocking calls on one thread the floor is 4 (bound): accept,
read, write, close. A readiness loop adds its share of `epoll_wait` and one registration. Today
about 7 (estimate, `BASELINE.md`); #115 measures it.

**Heap allocations per request.** A response that is prepared once and written from a constant
buffer needs 0 allocations (bound). Today 30 to 40 (estimate, `BASELINE.md`); #113 measures it.

**CPU time per request.** The floor is what the kernel alone costs: a reference program that only
accepts, reads once, writes a constant and closes, measured on the same machine by #118 (scenario
`floor-poll`, symbol `cpu_floor_us`, placeholder). The server's own cost comes from #116
(`cpu_us_*`, placeholders). Until both exist, the CPU limit above is illustrative.

**Memory for a visitor who is only looking.** 0 bytes (bound), reached by design: between polls no
connection stays open, so a visitor costs memory only during the 80 ms or so (computed, `T(60)`)
that one exchange lasts.

**Bandwidth.** The link divided by the bytes of one visit, `capacity.py`'s `limit_down`: 269 new
visits per second on an assumed 100 Mbit/s (computed). It is the binding limit today.

## 5. What the model leaves out

- TLS and HTTP/2 between the visitor and a CDN edge: record headers, handshakes, header compression.
- Ethernet framing (14 bytes of header, 4 of checksum, 20 of preamble and gap per frame).
- IPv6: 20 more header bytes per packet.
- Retransmissions and lost packets.
- The cost of registration: rare by construction (one per person per day), so it is left out of a visit.
- The tunnel or CDN in front of the origin, which changes both the number of requests that reach
  the origin and the address they come from.
- The visitor's own device (rendering, battery): topic `front-rendering`.

## Checking `scripts/bounds.py`

The page as served is the document `build.rs` joins from `static/` (`docs/FRONTEND.md`), so it is
measured from the server, not from `static/index.html`, which is now only the skeleton:

```
./scripts/dev.sh build
./.bin/server --page | python3 scripts/bounds.py -
- raw=35125 h0=5.657 h0_bound=24838 gzip9=13740 brotli11=12389 zstd19=13392 xz9e=13172
python3 scripts/bounds.py static/qr.js    # the file was deleted by #78; kept as history
static/qr.js raw=20387 h0=5.459 h0_bound=13913 gzip9=7359 brotli11=6433 zstd19=7045 xz9e=6868
```

(measured, 2026-12-22, on the development laptop with gzip 1.15; `raw`, `h0` and `h0_bound`
are exact, the compressor columns can move by a few bytes between tool versions, and are `na`
where a tool is missing.)
