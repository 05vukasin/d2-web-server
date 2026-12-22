# Counters

Deterministic numbers about the server: the same code and the same request always give the same
result, however busy the laptop is. Unlike requests per second, implementers may measure and
report these themselves (rule 4 of `CLAUDE.md`).

## Allocations per request

### How it works

In the test build only (`#[cfg(test)]`), the program's global allocator is `Counting`
(`src/alloc_count.rs`): the system allocator with two counters in front, the number of calls and
the number of bytes requested. The counters are thread-local, so a test measures only what its own
thread did, even while the test harness runs other tests on other threads at the same time. The
release binary does not contain this code and is byte for byte the same as without it.

Each test answers one request the way a worker does once the bytes are in its buffer:
`request::parse`, then `http::answer_prepared`, or `http::answer_dynamic` when there is no prepared
answer. There is no socket: reading and writing one does not allocate. The test thread itself
answers, which is what makes a per-thread count correct.

### What is counted

- Every call to `alloc`, `alloc_zeroed` and `realloc` made by the thread that answers, from just
  before `request::parse` is called until the answer is chosen or built, and the sum of the requested sizes
  (for `realloc`, the new size). A `realloc` counts as one allocation: growing a `Vec` or a
  `String` is a visit to the allocator too.

### What is not counted

- Frees.
- The socket: `accept`, `recv`, `send` and `close` allocate nothing.
- The worker's request buffer (6,144 B), output buffer and pointer to the prepared set: each worker
  makes them once, before its first connection (`http::Worker::new`), and reuses them for every
  request.
- Handing the connection to the thread pool. In the real server the pool's channel allocates a
  block roughly once per 31 messages; this cost is known and outside the window.
- One-time costs: the first use of some standard-library facilities (and the page's ETag, computed
  once per process) allocates once per process or per thread. Each test therefore serves the same
  request twice and reports the second measurement, so the numbers do not depend on test order.

### How to run it

```
./scripts/dev.sh test alloc_ -- --nocapture
```

prints one line per request. The requests carry the `browser` header profile of the load generator
(`src/bin/loadgen/browser_headers.txt`), so the counts reflect what a browser sends.

### Current numbers

| Test | Request | Status | Allocations | Bytes |
|---|---|---|---|---|
| `alloc_state_304` | `GET /api/state` with the current ETag | 304 | 0 | 0 |
| `alloc_state_200` | `GET /api/state` | 200 | 0 | 0 |
| `alloc_state_head` | `HEAD /api/state` | 200 | 0 | 0 |
| `alloc_page_200` | `GET /` | 200 | 0 | 0 |
| `alloc_page_304` | `GET /` with the current ETag | 304 | 0 | 0 |
| `alloc_register_rejected` | `POST /api/register` with a wrong JMBG control digit | 400 | 42 | 244 |

### Budgets

Each test fails when its count exceeds a budget constant at the top of the test module in
`src/alloc_count.rs`; the budgets equal the numbers above. So an allocation added on a hot path is
a failing test.

- A pull request that removes allocations lowers the budget in the same change.
- Raising a budget needs a sentence in the pull request saying what was bought with it.

## The `counters` command

```
./scripts/dev.sh counters [--check docs/budgets.tsv] [--no-alloc]
```

builds, then prints one Markdown table of every counter below, the system calls per request by
name (when `strace` is installed), and one machine-readable line `counters key=value ...`. The
script is `scripts/counters.py`; the servers it measures are started by `scripts/harness.py` on a
free port with a temporary data folder. It sends a few thousand sequential requests and takes
under a minute.

**Running it is not benchmarking.** Every number is a property of the code (how many bytes, how
many packets, how many calls into the kernel, how many bytes of memory), not of how fast the laptop
happens to be. Anyone may run it at any time and paste the rows that changed into a pull request
(`.github/pull_request_template.md`). It prints no timings on purpose.

A counter that cannot be taken prints `na`, and the "How" column says why. `--no-alloc` skips the
allocation rows, which run the unit tests and so take the build lock. The command as a whole is
deliberately *not* run under the lock: its allocation step calls `./scripts/dev.sh test`, which
takes the lock itself and would otherwise wait for ever on its own parent.

### Filling

Most counters are taken against a server whose three races are full. `harness.py` starts one
server, registers people from `data/citizens.csv` in file order through the real API until every
race is full (a refused registration just moves to the next person), and keeps the resulting
journal. Every later server starts from a copy of that journal, so it is full without registering
again. Unlike `test/fill.py` this uses no randomness and writes no `test/tokens.json`.
`python3 scripts/harness.py selftest` starts a server, fills it, checks that every race is full,
and prints `harness ok`; CI runs it before the counters.

### Differences of two runs

A per-request number is never "total divided by requests". The load generator primes each kind
of request before it starts (learning an ETag costs one extra exchange), and a server spends calls
on starting and stopping. So every per-request counter is measured twice, over a small and a large
number of requests, and the difference is divided by the difference in requests. Everything that
does not grow with the number of requests cancels out.

### Size of the program

- `binary_bytes`: size of `.bin/server`.
- `rust_lines_server`: lines of `src/*.rs`, the server only (not the load generator in `src/bin`).

### Bytes on the wire

From `loadgen probe` against a full server, browser header profile:
`page_head_bytes`, `page_body_bytes` (`GET /`), `state_head_bytes`, `state_body_bytes`
(`GET /api/state`, all places taken), `state_304_bytes` (`total_bytes` of the unchanged state,
head and body together) and `req_bytes_state_304` (the request a browser sends for it).

### Packets and IP bytes per exchange

`packets_state_304`, `ip_bytes_state_304`, `packets_page`, `ip_bytes_page`: the loopback device's
`rx_packets` and `rx_bytes` (`/sys/class/net/lo/statistics/`) are read before and after
`loadgen run --conns 1 --requests N`, for N = 1 and N = 1001, and the difference is divided by
1000. Loopback counts every packet exactly once, and counts bytes at IP level: IP header, TCP
header and payload, both directions. Other programs use loopback too, so before each run the
counters must stand still for half a second (at most three tries); each run size is measured three
times and the smallest is kept, because foreign traffic can only add. Packets are printed with two
decimals, bytes with one.

Loopback has an MTU of 65,536 bytes, so the page travels in one or two segments here. On a real
link a segment carries about 1,448 bytes; the cost model computes segments from bytes.

`packets_state_304` repeats exactly (10.00). The other three rows move a little between runs,
which is the kernel's timing, not the code: `ip_bytes_state_304` by 0.1 (1049.9 or 1050.0), and
the page rows in the first decimal (packets between 11.90 and 11.99), because with a 35 KB answer
how often the client's kernel sends a window update depends on when the client reads.

### System calls per request

`syscalls_state_304`, `syscalls_page`: the server is started as a child of `strace -f -c -o FILE`,
sent 200 sequential requests, and stopped (strace writes its summary only when the program ends).
The same again with 1,200 requests; the difference of the totals divided by 1,000 is the count per
request. Below the table, the differences per system call that are not zero are listed by name,
because the names say where to look. `futex` (waking a worker) moves by a few percent with
scheduling, so the value has one decimal and its budget is a whole number above it.

`IO=threads ./scripts/dev.sh counters` measures the thread pool instead of the event loop
(`scripts/harness.py` passes `IO` on to every server it starts). Measured for #28, one request per
connection, sequential:

| | Event loop (default) | `IO=threads` |
|---|---|---|
| per request | 6.0: `accept4` 2, `epoll_wait` 1, `recvfrom` 1, `sendto` 1, `close` 1 | 10.0: `accept4` 1, `setsockopt` 2, `recvfrom` 1, `sendto` 1, `close` 1, `futex` 4 |

The loop's second `accept4` is the one that answers "nobody else is waiting" and ends the batch; with
several connections waiting it and `epoll_wait` are shared by all of them. No `epoll_ctl` appears:
the request is read right after `accept`, answered and closed before the socket is ever added to
epoll (docs/EVENT_LOOP.md).

Every server these scripts start runs **one event loop** unless `LOOPS` is set (`scripts/harness.py`):
the server's own default is one loop per core, and a counter must not change with the machine.
`LOOPS=4 ./scripts/dev.sh counters` measures four loops. Measured for #31 with one sequential client:
6.0 per request with `LOOPS=1`, as before; 7.4 (`state-304`) and 7.1 (page) with `LOOPS=4`, the extra
`accept4` and `epoll_wait` (0.6 to 0.7 of each) being a loop woken for a connection another loop took
first (docs/EVENT_LOOP.md, "Several loops").

`strace` must be installed, and because `kernel.yama.ptrace_scope` is usually 1 it can only trace a
program it started itself, which is what the command does. **Without `strace` these rows are `na`.**
To have them locally, the owner installs it once (`sudo pacman -S strace`, or
`sudo apt-get install strace`). CI installs it, so the CI job summary always has the numbers.

`rw_syscalls_state_304` is the fallback that needs no tool: `syscr + syscw` from `/proc/PID/io`,
measured as a difference like the others. It counts only `read`-like and `write`-like calls, and
today it is **0.0**: the standard library talks to sockets with `recv` and `send`
(`send` with `MSG_NOSIGNAL`, so a closed peer cannot kill the process with `SIGPIPE`), which
`/proc/PID/io` does not count. The row is kept because a change that moves socket I/O to
`read`/`write` (or `readv`/`writev`) shows up in it.

### Allocations

`allocs_state_304`, `allocs_page_200`: the `alloc request=...` lines of
`./scripts/dev.sh test alloc_ -- --nocapture --test-threads=1` (the section above). Their budgets
stay in the Rust tests.

### Idle memory and threads

`threads`, `rss_idle_kb`, `rss_anon_idle_kb`: `Threads`, `VmRSS` and `RssAnon` from
`/proc/PID/status`, half a second after the server accepted its first connection. `RssAnon` is the
program's own memory and repeats within a few kB; `VmRSS` also counts pages of the executable and
the C library that happen to be resident, so it moves by tens of kB between runs.

### Memory per open connection

`anon_bytes_per_open_conn`: `RssAnon` is read, `loadgen hold ADDR --conns 1000 --seconds 2` is
started, and 300 ms after it prints `hold ready`, `RssAnon` is read again; the difference times
1024, divided by 1000. `anon_bytes_per_half_request` is the same with `--partial` (every connection
sent half a request head). `fds_per_open_conn` is the difference in entries of `/proc/PID/fd`
divided by 1000. The read happens soon because the server closes a silent connection after its
deadline (5 to 6 s in the event loop, 3 s once a worker reaches it with `IO=threads`).

With the thread pool only 16 connections are being read at any moment and the rest wait in a
queue, so both memory numbers are small (45 B, the queue entry). In the event loop every connection
is being read: 90 B per idle connection and 102 B per connection that sent half a request (measured
for #28), which is its slot in the table (88 B) plus the copy of the half request. Kernel memory per
connection (socket buffers) is not included; it needs root (`./scripts/dev.sh footprint conn`).

### Budgets

`docs/budgets.tsv` is tab-separated, one ceiling per line: `key`, `max`, `comment`. With
`--check FILE` the command prints one line per counter that is greater than its ceiling and exits
with status 1; CI runs it for every pull request. A counter that is `na` never fails.

A budget is a ceiling, not a target. A pull request that must exceed one raises the number in the
same pull request and says what was bought with it, so every regression is a visible, reviewed
line. The maintainer lowers ceilings from time to time. Allocation budgets stay in the Rust tests.
