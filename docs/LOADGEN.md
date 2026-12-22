# The load generator

`loadgen` is the tool this project uses to send requests to the server and to say exactly what
came back. It is a second binary of the same crate (`src/bin/loadgen/`), standard library only,
built by `./scripts/dev.sh build` and copied to `.bin/loadgen`.

This document describes the foundation (request templates, one exchange, the `probe` mode, the
latency histogram) and the `run` mode built on it, which sends load in closed or open loop and
prints one result line.

## Why our own tool

- Nothing else is available on the development laptop (`ab`, `wrk`, `wrk2`, `hey`, `oha` are not
  installed) and the project takes no external crates.
- The server answers one request per connection and closes. A load tool must therefore open a
  new TCP connection for every request, send headers of realistic size, and treat "the server
  closed the connection" as the normal end of a response. Most tools assume keep-alive.
- A browser sends about 400 bytes of headers; the size and number of headers is what the parser
  pays for. The earlier prototype sent 60 bytes.
- Every number we quote is then produced by code the owner can explain.
- It shares no code with the server: a load generator that used the server's parser would share
  its mistakes.

## Command line

```
loadgen probe ADDR [--request NAME]... [--headers browser|minimal] [--timeout MS]
```

- `ADDR` is `IP:PORT`, for example `127.0.0.1:7878`. No host names: no DNS in a measurement tool.
- Without `--request`, `probe` sends `page`, `page-304`, `state`, `state-304`, `not-found`, in
  that order. `register-full` is sent only when asked for, because on a race that is not full it
  would create a registration.
- `--headers` defaults to `browser`, `--timeout` to `5000` milliseconds.
- An unknown argument prints the usage text to standard error and exits with status 2.

```
loadgen run ADDR --scenario NAME (--conns C | --rate R [--workers W])
            [--warmup SECONDS] (--duration SECONDS | --requests N)
            [--headers browser|minimal] [--timeout MS]
```

- Exactly one of `--conns` (closed loop, 1 to 4096) or `--rate` (open loop, 1 to 1,000,000
  requests per second). `--workers` (open loop only, 1 to 8192) defaults to 256.
- `--warmup` defaults to 2, `--duration` to 10; both accept decimals such as `0.5`.
- `--requests N` is allowed only with `--conns`: exactly N exchanges, no warm-up, then stop. It
  exists so that deterministic counters can be taken over an exact number of requests. It cannot
  be combined with `--duration` or `--warmup`.
- `--scenario` is one request name from the table below, or `mix`.
- Invalid combinations print the usage text to standard error and exit with status 2.

## Requests

| Name | Request line | Extra headers | Body |
|---|---|---|---|
| `page` | `GET / HTTP/1.1` | | |
| `page-304` | `GET / HTTP/1.1` | `If-None-Match: <ETag learned from page>` | |
| `state` | `GET /api/state HTTP/1.1` | | |
| `state-304` | `GET /api/state HTTP/1.1` | `If-None-Match: <ETag learned from state>` | |
| `register-full` | `POST /api/register HTTP/1.1` | `Content-Type: application/x-www-form-urlencoded`, `Content-Length: <n>` | `name=Ana+Petrovi%C4%87&jmbg=0101990715557&email=load%40example.rs&race=21&shirt=M` |
| `not-found` | `GET /nope HTTP/1.1` | | |

A request is: request line, `Host: <ADDR>`, the header profile, the extra headers, an empty line,
the body. Every line ends with CR LF.

### Header profiles

- `browser`: the nine lines of `src/bin/loadgen/browser_headers.txt`, what a current desktop
  browser sends with a same-origin `fetch()`. It says `Connection: keep-alive` because a browser
  does (the server answers `Connection: close` and closes), and it advertises compression because
  a browser does, so once the page is served compressed the tool measures what a browser gets.
  With `Host: 127.0.0.1:7878`, `page` is 395 bytes, `state` 404 bytes and `state-304` 439 bytes
  (with an 18-character ETag).
- `minimal`: no lines; the request is the request line, `Host`, the extra headers and the empty line.

### Learning the ETag ("priming")

Before a `*-304` request can be sent, the tool sends the base request (`page` or `state`) once and
takes the value of its `ETag` response header (name compared case-insensitively). If there is no
`ETag`, it uses the literal `"0"` (with the quotes), so the same template also works against a
server that has no ETags.

## One exchange

Connect, send the whole request with one write, read until the server closes the connection,
then check what arrived.

- The response must start with `HTTP/1.1 ` and a three-digit status, otherwise `malformed`.
- The head ends at the first empty line (CR LF CR LF). `head_bytes` counts everything up to and
  including it; `body_bytes` is the rest.
- If the head has `Content-Length`, it must equal `body_bytes`, otherwise `length`.
- The tool reads to the end of the stream and does not stop at `Content-Length`: closing is part
  of this server's contract, and a server that forgets to close must show up as `timeout`.
- When a server closes a socket while unread request bytes are still in its receive buffer, Linux
  sends a reset instead of a normal close, and the client can see `ConnectionReset` after the
  whole response arrived. So a reset after a complete response (head present and `Content-Length`
  satisfied, or a `304` with an empty body) counts as success.

### Failures

| Failure | When |
|---|---|
| `connect` | `ConnectionRefused` while connecting |
| `timeout` | `TimedOut` or `WouldBlock` in connect, write or read |
| `reset` | `ConnectionReset`, `BrokenPipe`, `ConnectionAborted`, or the server closed before sending a complete head |
| `ports` | `AddrNotAvailable` or `AddrInUse` while connecting: the generator's machine ran out of local ports |
| `malformed` | the response does not start with a valid status line |
| `length` | `Content-Length` disagrees with the body that arrived |
| `other` | any other I/O error |

Failures are counted by cause because "the generator ran out of ports" and "the server reset the
connection" lead to opposite conclusions.

## Output of `probe`

One line per request, fields separated by one space:

```
probe request=state-304 status=304 req_bytes=439 head_bytes=74 body_bytes=0 total_bytes=74 micros=212
```

`total_bytes` is `head_bytes + body_bytes`. `micros` is the time from just before connect to the
end of the stream; it is informative, everything else is deterministic. A failed request prints
`probe request=state-304 error=timeout`; the remaining requests are still tried and the exit
status is 1. The exit status is 0 when every request succeeded.

## The latency histogram

`src/bin/loadgen/hist.rs` keeps latencies in 1024 counters (8 KB per thread) whatever the length
of the run. Storing every sample would cost 4 bytes × 100,000 requests per second × the duration
(24 MB per minute, estimate) plus a sort of millions of values at the end, and those megabytes
would pass through the generator's caches while it is supposed to be measuring.

- Values are whole microseconds, clamped to at most 2^36 − 1.
- Bucket of `v`: `shift = max(0, floor(log2 v) − 5)` (0 for `v < 64`), `index = shift × 32 + (v >> shift)`.
- Values 0 to 63 are counted exactly. Above that every power of two is split into 32 equal
  buckets, so a bucket is at most 1/32 (3.125 %) as wide as its lower bound.
- Reverse: for `index < 64` the bucket holds exactly `index`. Otherwise `shift = index / 32 − 1`,
  lower bound `(index − shift × 32) << shift`, width `1 << shift`.
- `percentile(p)`, `p` in (0, 100]: `rank = ceil(p / 100 × count)`, at least 1; walk the buckets
  until the running sum reaches `rank`; return that bucket's upper bound, but never more than the
  largest value recorded. The tool therefore never reports a latency smaller than the true one.
  An empty histogram reports 0.
- It also keeps `count`, `sum` (for the mean), `min` and `max`, and can `merge` another histogram:
  each thread fills its own and the main thread merges them.

Worked examples (the unit tests use them):

| Value | Index | Bucket covers |
|---|---|---|
| 63 | 63 | 63 |
| 64, 65 | 64 | 64..65 |
| 127 | 95 | 126..127 |
| 128 | 96 | 128..131 |
| 500 | 158 | 496..503 |
| 1,000,000 | 509 | 999,424..1,015,807 |

## Closed loop and open loop

`run` sends load in one of two ways, which answer two different questions.

- **Closed loop** (`--conns C`): C threads, each sends the next request as soon as the previous
  one has been answered. It answers "how many requests per second can the server finish?". It
  cannot answer "how long does a visitor wait?", because of coordinated omission (below).
- **Open loop** (`--rate R`): requests are due at fixed moments, R per second, whether or not
  earlier ones have been answered. This is how real visitors behave: they do not wait for each
  other.

Both modes run the same worker loop (`src/bin/loadgen/run.rs`); only the start time of the next
request differs. All threads take request indices from one shared atomic counter. Every thread
keeps its own histograms and counters and hands them back when it ends; the main thread merges
them, so there are no locks on the hot path. Threads get a 128 KB stack, so that thousands of
workers do not reserve 8 MB of address space each. All threads are created first and then
released together by a barrier.

Closed loop: take the next index `i`, stop if the run is over, note the time, perform the
exchange, record it. Latency is from just before connect to the end of the stream. With
`--requests N` the counter decides: indices `>= N` are not executed, so exactly N exchanges
happen whatever the number of connections.

Open loop, for each worker:

1. `i = counter.fetch_add(1)`; the request is due at `start + i × 1,000,000,000 / R` nanoseconds,
   computed from `i` every time, never by adding an interval repeatedly, so rounding does not
   accumulate.
2. If the due time is at or after `start + warmup + duration`, stop.
3. Wait until the due time: if it is more than 200 microseconds away, sleep until 100
   microseconds before it, then spin until the clock reaches it. A sleep alone overshoots by tens
   of microseconds (Linux timer slack is 50 microseconds by default, plus scheduling delay), which
   at high rates is a whole interval.
4. `lag` = now minus the due time (zero when on time). Perform the exchange.
5. Record `latency = end − due` (the corrected value), `service = end − actual start` and `lag`.

If the clock passes `start + warmup + duration + 5 s`, workers stop taking indices; scheduled
requests that were never started are reported as `dropped` (the number of indices whose due time
is before the end, minus the number actually started). The number of requests in flight can
never exceed `--workers`.

### Priming and the expected status

Before the run, each request kind of the scenario is prepared (an ETag is learned for a `*-304`
request) and then sent once. The status of that answer becomes the expected status of that kind
for the whole run; a later answer with a different status counts as `err_status`. A run measures
a steady state, so whatever the first answer was must stay. If priming fails, the tool prints
`run error=<failure> request=<name>` and exits with status 1.

### The scenario `mix`

One hundred slots, chosen by the request index `i` so that no random numbers are needed:
`i % 100` in {0, 20, 40, 60, 80} is `page`; in {10, 30, 50, 70} is `state`; 90 is
`register-full`; every other value is `state-304`. That is 5 % page, 4 % full state, 1 % rejected
registration, 90 % "nothing new". The weights are an assumption, owned by the cost model: a
visitor who keeps the tab open for five minutes loads the page once and asks twenty times.

`register-full` is meant to be refused because its race is full. Against a server whose three
races are full, every exchange of a `mix` run gets its expected status (`ok` equals `requests`).
Against a server with free places, priming registers the person once (status 201, which then
becomes the expected status) and every later attempt is refused for another reason (the person is
already registered), so `err_status` is greater than 0. Run `mix` against full races.

## Coordinated omission

Coordinated omission is the error a closed-loop tool makes when it reports latency. Example: 10
connections, the server normally answers in 1 ms, so the tool sends about 10,000 requests per
second. During a 10-second run the server freezes once, for 1 second. Each of the 10 connections
is stuck in one request during the freeze, so the tool records 10 samples of 1 second and about
90,000 samples of 1 ms. Ten in ninety thousand is 0.011 %: the tool reports "p99.9 = 1 ms" for a
server that was unreachable for a tenth of the test. The tool coordinated with the server: it
stopped sending exactly when the server stopped answering, and so omitted the 10,000 requests
that real visitors would have sent during that second.

The open-loop mode avoids this by keeping a schedule. Request number `i` is due at
`start + i / R`. If it cannot be sent on time because every worker is still waiting for the
frozen server, it is sent late, and its latency is measured from the moment it was due, not from
the moment it was sent. In the example all 10,000 requests due during the freeze are recorded,
with latencies spread evenly between 0 and 1 second: p95 is 0.5 s and p99 is 0.9 s, which is what
visitors would have experienced.

The result line shows both: `p99_us` is the corrected latency and `svc_p99_us` the latency from
the actual send. In open loop the gap between them is exactly the error a closed-loop tool would
hide. The unit test `open_loop_charges_a_stall_to_every_request_that_was_due` demonstrates it
with a test server that sleeps 300 ms once: the open-loop p90 is at least 100 ms, the closed-loop
p90 against the same kind of server stays under 50 ms.

## Warm-up

The first requests hit cold caches and a CPU that has not yet raised its frequency. A request is
recorded only if its start (closed loop) or its due time (open loop) is at or after
`start + warmup`. Earlier ones are sent and counted in `issued` but appear in no other number.
A run with `--requests` has no warm-up.

## The result line

Exactly one line on standard output, fields separated by one space, always all of them, in this
order:

```
run mode=open scenario=state-304 headers=browser conns=0 rate=5000 workers=256 warmup_s=3 duration_s=20.000 issued=115002 requests=100000 ok=100000 rps=5000.0 err_connect=0 err_timeout=0 err_reset=0 err_ports=0 err_malformed=0 err_length=0 err_status=0 err_other=0 req_bytes=439 resp_bytes=74 bytes_out=43900000 bytes_in=7400000 p50_us=95 p90_us=130 p99_us=240 p999_us=900 max_us=3100 mean_us=101 conn_p50_us=31 conn_p99_us=80 svc_p50_us=95 svc_p99_us=239 lag_p99_us=14 late=0 dropped=0
```

(An illustration of the format, not a measurement.)

| Field | Meaning |
|---|---|
| `mode` | `closed` or `open` |
| `conns`, `rate`, `workers` | as given; the ones that do not apply are 0 |
| `duration_s` | length of the measured window actually used, three decimals (with `--requests`: the wall time of the run) |
| `issued` | every exchange the tool performed, including priming and warm-up |
| `requests` | exchanges in the measured window, successful or not |
| `ok` | of those, the ones that succeeded with the expected status |
| `rps` | `ok / duration_s`, one decimal |
| `err_*` | the seven failures of one exchange (see Failures) plus `err_status`, a wrong status |
| `req_bytes`, `resp_bytes` | bytes sent and received per successful exchange (integer mean) |
| `bytes_out`, `bytes_in` | totals over successful exchanges in the window |
| `p50_us` ... `mean_us` | latency of successful exchanges in microseconds; in open loop this is the corrected latency |
| `conn_p50_us`, `conn_p99_us` | time spent in connect alone |
| `svc_p50_us`, `svc_p99_us` | latency measured from the actual send; equal to `p50_us`, `p99_us` in closed loop. In open loop the gap between `p99_us` and `svc_p99_us` is exactly the coordinated omission a closed-loop tool would hide |
| `lag_p99_us` | how late requests were started (open loop; 0 in closed loop) |
| `late` | recorded requests started more than 1000 microseconds late |
| `dropped` | scheduled requests never started (open loop) |

The exit status is 0 if `ok` is greater than zero, otherwise 1.

## How fast can the generator itself go

The generator runs on the same machine as the server and competes with it for CPU. In open loop,
if the generator is the bottleneck, `lag_p99_us` and `late` grow while the server is fine. **A
result with `late` above 1 % of `requests` measures the generator, not the server**: raise
`--workers` or give the generator more cores. In closed loop the same limit shows up as a server
that never looks busy while the generator's threads use their cores fully.
