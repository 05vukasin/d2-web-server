# Profiling: where the time of one request goes

The claim to defend is "this server is close to what the machine can do". This document answers
it with two instruments and the numbers they gave:

- **`floor`** (`src/bin/floor.rs`, 50 lines): the kernel-floor reference server. One thread, a
  loop of `accept`, one `read` into a buffer on the stack, one `write` of a fixed 60-byte answer,
  `close`. It is the least any program can do for one request on its own connection. Whatever it
  costs per connection is the kernel's own work of accepting, answering and closing a TCP
  connection; the gap between it and the real server is the cost of everything this project wrote.
- **`./scripts/dev.sh profile`** (`scripts/profile.py`): runs the server and the floor one after
  the other under the same load, on the same core, and prints for each the system calls, the
  user-space instructions, the CPU time per request split by thread and by user/kernel, the work of
  the whole core, and the memory map.

**Short answer.** With the server's core fully busy, one request costs the core 29.5 to 31.5 µs.
The floor costs 28.0 to 28.5 µs. The server is therefore at 90 to 95 % of the floor: no program
that accepts, answers and closes one connection per request through these four system calls can be
more than 5 to 10 % cheaper on this machine. Only about 2 µs of a request (6 to 8 %) is this
project's own code running in user space, and two thirds of that is the request parser. This
explains the puzzle from #32 (below): the thread pool and the event loop both stayed at about
30,000 requests/s on one core because the cost they share, the kernel's per-connection work, is
almost all of the cost.

## How the numbers were taken

```
./scripts/dev.sh profile [--record] [--reps N] [--smoke]
```

builds the release server, the load generator and the floor (and with `--record` a second copy of
the server for `perf`, below), then holds the machine-wide build lock for the whole run, because the
runs are load and two of them at once would measure each other. A run of `--reps 3 --record` takes
three to five minutes, most of it waiting for the kernel's connection table (below).

- The measured program runs on **core 2** (`taskset -c 2`). Its SMT sibling (core 3) is left out;
  the load generator runs on the other 14 cores (0, 1, 4 to 15). Every server starts from a full
  journal (`scripts/harness.py`), with `LOOPS=1` and the rate limits off, the same as the counters.
- Every request is the load generator's `state-304`: `GET /api/state` with the current ETag, 440
  bytes with the browser header profile, answered by a 60-byte `304`. The floor sends a 60-byte 304
  of the same shape (`HTTP/1.1 304`, `Connection:close`, an 18-character ETag), so both put the
  same bytes and the same packets on the wire.
- Before each repetition the server answers 100 requests that are not measured (first-use costs:
  page faults, the allocator's set-up).
- **Per-thread CPU time** is the difference of `/proc/PID/task/TID/schedstat` (nanoseconds on a
  CPU, exact) before and after the run, divided by the number of exchanges (`issued`, priming
  included). The split into user and kernel time uses the ratio of `utime` to `stime` in
  `/proc/PID/task/TID/stat`, which the kernel keeps in 10 ms ticks: that split is good to about
  ±1 µs per request, which is why `perf stat` gives the user part a second time, exactly.
  Context switches come from `voluntary_ctxt_switches` + `nonvoluntary_ctxt_switches` in the
  thread's `status`.
- **The whole core** comes from the `cpu2` line of `/proc/stat`. This kernel is built with
  `CONFIG_IRQ_TIME_ACCOUNTING`, so time spent in interrupts and softirqs (the kernel's deferred
  network processing) is *not* charged to the thread that happened to be running. The per-thread
  numbers therefore leave it out, and the core line adds it back: core time per request = the
  threads + interrupts and softirqs + other programs that ran on that core. It is printed only for
  the closed loop, where our process fills the core; at 5,000 requests/s the core is mostly idle and
  other programs on the laptop use it.
- **System calls**: `strace -f -c`, 2,200 sequential requests minus 200, divided by 2,000, the
  method of `./scripts/dev.sh counters`.
- **Instructions and cycles**: `perf stat -e instructions:u,cycles:u`, the same two sequential
  runs. `kernel.perf_event_paranoid` is 2 on this laptop, which lets an unprivileged user count
  only the user-space part of their own programs (`instructions:k` answers "not supported").
  The software events `task-clock` and `context-switches` get the same user-only limit and gave
  numbers that did not agree with `/proc` (the same 45.1 µs for both programs), so they are not
  used.
- **Functions** (`--record`): `perf record -e cycles:u -F 4999 -g` on `.bin/server.prof`, a copy
  of the release build with its symbols kept, line tables and frame pointers
  (`RUSTFLAGS="-C force-frame-pointers=yes"`, set for that one command only). It is built in its own
  profile folder (`target-…/profiling/`), so it never disturbs the release build: after it,
  `./scripts/dev.sh build` took 0.08 s (nothing to do), and `.bin/server` is 721,760 B before and
  after this change. Only user space is visible (see "Not shown").
- **Two loads**, both from the load generator on the other cores:
  - *open 5000/s*: requests on a fixed schedule, 5,000 per second, 0.5 s warm-up and 2 s measured
    (12,502 exchanges). Far below what either program can do, so the program sleeps between
    requests and is woken for each one.
  - *closed 64*: 64 connections, each sending again as soon as it is answered, exactly 20,000
    exchanges. The core is full (98 % busy) and the event loop serves many connections per wake-up.
- **Repetitions**: three of each, shown as median (lowest to highest).

**What the machine was doing.** The development laptop (AMD Ryzen 7 7735U, 8 cores / 16 threads,
Linux 6.18, CachyOS), shared with other work: the load average was 1.0 to 3.1 during the runs, and
other implementers' processes could run on any core, including core 2 (the "other programs" column
says how much they took from it: 0.3 to 0.8 µs per request). The clock frequency was not fixed or
measured. That is why only CPU time **per request** is reported here, with its spread: it does not
depend on how many requests per second the run happened to reach. The requests per second that the
script prints only say how hard the load was; they are not a benchmark (rule 4 of `CLAUDE.md`).

The numbers below are from two complete runs on commit 0eda6a3 (the parent of this change),
22:36 and 22:44 on 2026-12-22; where they differ, both are given.

## Per request, side by side

| | server | floor | difference |
|---|---|---|---|
| system calls (sequential) | 6.0: `accept4` 2, `epoll_wait` 1, `recvfrom` 1, `sendto` 1, `close` 1 | 4.0: `accept4` 1, `recvfrom` 1, `sendto` 1, `close` 1 | 2 |
| user-space instructions (`perf stat`, sequential) | 9,465 to 9,478 | 118 | about 9,350 |
| user-space cycles (the same) | 6,276 to 7,128 | 701 to 784 | about 6,000 (about 2 µs) |
| **closed 64, core full** | | | |
| the program's threads | 18.7 to 19.2 µs | 16.8 to 17.3 µs | 1.9 µs |
| of it user (ticks, ±1 µs) | 2.0 to 2.5 µs | 1.0 to 1.5 µs | |
| of it kernel (ticks, ±1 µs) | 16.7 to 17.2 µs | 15.7 to 16.0 µs | about 1.1 µs |
| interrupts and softirqs on the core | 10.5 to 11.5 µs | 11.0 µs | about 0 |
| other programs on the core | 0.3 to 0.8 µs | 0.3 to 0.5 µs | |
| **the core, in total** | **29.5 to 31.5 µs** | **28.0 to 28.5 µs** | **1.5 to 3.0 µs** |
| context switches | 0.0 | 0.0 | |
| floor / server | | | 90 to 95 % |
| **open 5000/s, sleeping between requests** | | | |
| the program's threads | 36.0 to 38.6 µs | 25.1 to 26.1 µs | 11 to 12.5 µs |
| of it user (ticks, ±1 µs) | 3.2 to 5.7 µs | 0.8 to 2.4 µs | |
| of it kernel (ticks, ±1 µs) | 32.8 to 34.4 µs | 24.5 to 25.7 µs | about 8.5 µs |
| interrupts and softirqs on the core | 17.6 to 18.4 µs | 16.8 µs | about 1 µs |
| context switches | 1.0 | 1.8 to 1.9 | |
| **the client, for scale** | | | |
| load generator, other cores, closed 64 | 60.8 to 61.7 µs, 92 % kernel | 61.0 to 61.7 µs, 91 % kernel | none |

The two helper threads used 0.0 µs per request: a `304` never leaves the loop (docs/EVENT_LOOP.md,
"Helper threads"). With `LOOPS=1` the loop is the main thread, named after the executable.

### How to read it

- **The core is the unit that matters for throughput.** At full load, 28.0 µs of core time per
  request is 1 / 28.0 µs ≈ 35,700 requests/s for the floor at 100 % of one core, and 29.5 to
  31.5 µs is 31,700 to 33,900 for the server. (The script's indicative rates were 33,900 to 35,100
  and 31,700 to 32,800, at 98 % busy.) A thread's own CPU time alone (18.7 µs) would suggest
  53,000 requests/s and would be wrong by a third, because a third of the core's work per request
  is softirq processing that the kernel accounts to nobody.
- **95 % kernel.** In the server's own thread under full load, user time is 2.0 to 2.5 µs of
  18.7 to 19.2, and of the whole core 2 µs of 29.5 to 31.5, 6 to 8 %. That is the most that
  making our code faster could ever save, even if it ran in zero time. The parser is not the
  problem; the number of connections, system calls and packets is.
- **The floor is not zero.** 28 µs per connection for a program with 118 user-space instructions
  per request. That is the price, on this kernel and this machine, of: two TCP handshake
  packets and the client's ACK, one data segment each way, two FINs and their ACKs (10 packets per
  exchange on loopback, `packets_state_304` in docs/COUNTERS.md), each through the IP layer,
  netfilter (connection tracking is loaded here and keeps an entry per connection), the loopback
  device and the TCP state machine; creating a socket and a file descriptor in `accept`, waking
  the client, and tearing the socket down in `close`.

### What the difference is made of

At full load the server costs 1.5 to 3.0 µs more per request than the floor (5 to 10 %). As far
as the tools see:

- **About 2 µs is our code in user space**: 9,465 instructions and about 6,300 to 7,100 cycles per
  request against the floor's 118 and 700 (`perf stat`), the same as the 2.0 to 2.5 µs from the
  ticks. `perf record` says where (closed 64, `.bin/server.prof`, shares of *user* samples only):

  | | share of user samples | share of the attributable ones |
  |---|---|---|
  | `[unknown]`, kernel addresses | 49 to 53 % | (see below) |
  | `d2_web_server::request::parse` | 30.5 to 34.0 % | 65 to 68 % |
  | `prepared::Set::find` (choosing the prepared answer) | 3.2 to 4.6 % | 6 to 10 % |
  | `core::str::converts::from_utf8` (the parser's text check) | 1.6 % | about 3 % |
  | `event_loop::Loop::advance_guarded` | 1.5 % | about 3 % |
  | `libc.so.6` (the library has no symbols, so its functions are not named) | 5.9 to 6.6 % | about 13 % |

  About half of the samples of a user-only profile land on kernel addresses: the counter
  overflows in user space, but the interrupt that records it arrives a few instructions later, on
  the way into the next system call (*skid*). They cannot be attributed and are left out of the
  last column. So the parser is about 1.3 µs of a 30 µs request: 4 % of the core.
- **About 1 µs is kernel work of the two extra system calls**: kernel time in the thread 16.7 to
  17.2 µs against 15.7 to 16.0. Under full load the loop's `epoll_wait` and its last `accept4`
  (the one that answers "nobody else is waiting") are shared by every connection of a batch, so
  they cost much less than the 2 calls per request of a sequential client.
- **Softirqs are the same** (10.5 to 11.5 against 11.0): the same packets, the same work.

**At 5,000 requests/s the gap is larger, 11 to 12.5 µs, and almost all of it is kernel time**
(32.8 to 34.4 µs against 24.5 to 25.7 µs). Here every request wakes the program: the server sleeps
in `epoll_wait` and is woken once per request (1.0 switch), the floor sleeps in `accept` and again
in `read` (1.8 to 1.9). The tools available here do not say which kernel functions make sleeping in
`epoll_wait` dearer than blocking in `accept`; that needs the kernel profile of the owner's steps
below. The server's user time also doubles (3.2 to 5.7 µs against 2.0 to 2.5 at full load): the
same instructions run with cold caches and branch predictors after each sleep. It costs capacity
nothing: 5,000 × 36 µs is 18 % of one core, and when the load rises the loop stops sleeping and the
cost falls to the full-load figure.

### The puzzle of #32: 10 system calls or 6, about 30,000 requests/s

Pinned to one core, the old thread pool (10 system calls per request: four `futex` to hand a
connection to a worker and wake it, two `setsockopt` for its timeouts) and the event loop (6) both
answered about 30,000 requests/s (docs/EVENT_LOOP.md, "The default number of loops"). The table
explains why that is not a contradiction:

1. On one core a request costs at least 28 µs whatever the program does. The loop costs 29.5 to
   31.5. Removing system calls could only ever move the second number towards the first.
2. The four calls the loop no longer makes, and the thread switch the pool needed per request,
   were worth a few microseconds out of about 30. The indicative throughput runs of #32 spread by
   more than that (27,000 to 31,000 requests/s for the same loop), so the gain could not show in
   them.
3. Not shown: the pool itself, because its code was removed in #32. The commit tagged
   `both-io-paths` still has it (`IO=threads`). Measuring it the same way would need that build
   and `IO=threads` added to the environment `scripts/harness.py` gives a server; this task did
   not do it.

What the loop bought is not throughput on one core; it is the robustness of docs/EVENT_LOOP.md: a
registration served in a millisecond behind thousands of silent connections, where the pool took
seconds.

### Is the server close to what the machine can do?

Yes, as long as the protocol is one request per connection: 90 to 95 % of the floor at full load,
with 6 to 8 % of the core in our own code. What could still move the number, in order of size:

- **Fewer connections**, not faster code: the floor is the price of a connection. Keep-alive (several
  requests per connection) or answering more visitors per request (docs/COST_MODEL.md) removes the
  floor itself for every request it saves; nothing in the request path can.
- **Fewer system calls per connection than four**: only with batching interfaces (`io_uring`
  submits many accepts, reads, writes and closes in one call), which is why the floor is "the floor
  for one `accept`, one `read`, one `write` and one `close` per connection", not a law of nature.
- **Our user time**, about 2 µs: at most 6 to 8 %, two thirds of it the parser.

## The loopback caveat

Client and server are on one machine here, and on loopback the kernel processes a packet on the
core that *sent* it: the server's `sendto` and `close` carry the client's receive processing with
them into the server core's softirq time, and the client's `connect` carries the server side of the
handshake (the listening socket's SYN handling, the new connection's creation) onto the client's
cores. The load generator's 61 µs per request, 92 % of it kernel, is that other half. So "the core"
here is the server's core's share of the work of *both* ends, the same for the floor and the
server, which makes the comparison fair but the absolute numbers specific to loopback. On the
reference virtual machine with real visitors (docs/DEPLOYMENT.md) the server's core does the whole
server side, receive included, and a virtual network card adds its own cost; the floor must be
measured there again (`.bin/floor` runs anywhere the server runs) before its number is quoted for
that machine.

A second trap of this method: every request is a new connection, and the kernel's connection
tracking keeps an entry per connection for two minutes after it closed (`nf_conntrack_max` is
262,144 here). The first version of the script opened about 100,000 connections per repetition,
filled the table, and the kernel then dropped new connections of every program on the laptop for
two minutes: the floor's run stalled with `k_syn_retrans=270` and timeouts. The script now opens
12,500 or 20,000 connections per repetition, waits while the table is more than half full, and
leaves a repetition that saw a SYN sent again out of the core line (it says so). docs/OS_LIMITS.md
describes the limit.

## The memory map of the running server

From `/proc/PID/smaps` after the closed-loop run (`LOOPS=1`, full races), grouped by the rule in
`mapping_group` of `scripts/profile.py`. *Size* is the address space reserved, *rss* what is in
memory now, *private dirty* the part that only this process holds and that the kernel could not
drop and read again from a file under memory pressure. kB:

| mapping | size | rss | private dirty | what it is | ours? |
|---|---|---|---|---|---|
| executable, code and read-only data | 708 | 700 | 16 | `.bin/server` as mapped from the file: machine code, the front end as served, tables; 16 kB of it is the RELRO page, written once by the loader and then made read-only | yes |
| executable, data and `.bss` | 8 | 8 | 8 | the program's global variables | yes |
| heap (main arena) | 348 | 308 | 308 | the state, the prepared answers, the loop's buffers | yes |
| main thread stack | 132 | 24 to 32 | 24 to 32 | the loop runs on the main thread | yes |
| anonymous, other | 704 | 72 | 72 | the two helpers' 256 KB stacks (only the touched pages count), thread-local storage, the tail of `.bss` | yes, through `std` |
| anonymous, thread arenas | 264 | 8 | 8 | the C library allocator's arenas for the helper threads | via the C library |
| anonymous, reserved | 130,820 | 0 | 0 | the untouched tails of those arenas (64 MiB reserved each) and guard pages: address space, not memory | no memory |
| C library (`libc.so.6`) | 2,376 | 1,596 | 24 | shared with every process on the machine; 24 kB are this process's own copy of its variables | no |
| other libraries, loader | 708 | 596 | 20 | `ld-linux-x86-64.so.2`, `libgcc_s.so.1` (unwinding), `/etc/ld.so.cache` | no |
| kernel-provided | 36 | 8 | 0 | `[vdso]` (the clock without a system call), `[vvar]` | no |
| **total** | 136,104 | 3,320 to 3,328 | 480 to 488 | | |

Peak resident (`VmHWM`) 3,320 to 3,328 kB. The floor, for comparison: 2,384 kB resident, 112 to
116 kB private dirty, 4 kB of heap. So of the 3.3 MB the server shows, about 2.2 MB are the shared
libraries and the parts of the executable any Rust program has; what this program itself holds
and nobody else could share is the 480 kB private dirty, of which 308 kB is heap.

How to read it against the 1 GB of the reference machine:

- File-backed pages (the executable's code, the libraries) can be dropped by the kernel at any time
  and read again from the file; the C library is in memory once for all processes. They are not
  the server's cost in the way the heap is.
- Private dirty pages (heap, stacks, data) stay until the process frees them, or go to swap.
- The 130 MB "reserved" is not memory at all.
- Memory per open connection is measured elsewhere: 90 B in the server per idle connection
  (`anon_bytes_per_open_conn`, docs/COUNTERS.md) and the kernel's socket memory
  (`./scripts/dev.sh footprint conn`, docs/FOOTPRINT.md).

## Not shown

What these tools cannot see on this laptop without privileges, said plainly:

- **Kernel functions.** With `perf_event_paranoid` 2 the 16 to 17 µs of kernel time in the thread
  and the 11 µs of softirq are one number each, not a list of functions. Which part is TCP, which
  netfilter, which the socket's creation and teardown, is not shown.
- **The pool of #32**, whose code is gone (see the puzzle above).
- **Clock frequency.** Cycles are converted to microseconds only as an estimate (about 3 to
  3.5 GHz); the CPU time from `/proc` does not need it.
- **Hardware events beyond instructions and cycles** (cache misses, branch misses) were not taken.
- **A real network** (see the loopback caveat).
- **The kernel's memory per connection** (socket buffers): needs root, `footprint conn` does it.

## Steps for the owner: the kernel side

Two ways; both leave the machine as it was.

**With `sudo`, no setting changed** (root may profile the whole machine and read kernel symbols):

```
sudo -v                                            # ask for the password now, not in the background
./scripts/dev.sh profile --record --smoke          # builds .bin/server.prof and .bin/floor
D=$(mktemp -d); cp data/citizens.csv "$D"
ADDR=127.0.0.1:7979 DATA="$D" LOOPS=1 LIMITS=off taskset -c 2 .bin/server.prof &
sudo perf record -a -C 2 -g -o /tmp/server.perf -- sleep 3 &
taskset -c 4-15 .bin/loadgen run 127.0.0.1:7979 --scenario state-304 --conns 64 --requests 20000
wait %2; kill %1
sudo perf report -i /tmp/server.perf --stdio --no-children --sort dso,symbol --percent-limit 0.5
sudo perf report -i /tmp/server.perf --stdio --no-children --sort dso
```

`-a -C 2` records everything that runs on core 2, the softirqs included, which a per-process
profile would miss. Do the same with `ADDR=127.0.0.1:7979 taskset -c 2 .bin/floor &` in place of
the server: the kernel functions that appear in both are the floor; those only in the server's are
ours. Counted instead of sampled:

```
sudo perf stat -a -C 2 -e cycles,instructions,cycles:k,instructions:k -- sleep 3
```

during the same load gives kernel instructions per request (divide by 20,000).

**Without `sudo` for every command** (until reboot, or until undone):

```
sudo sysctl -w kernel.perf_event_paranoid=1 kernel.kptr_restrict=0
./scripts/dev.sh profile --record
# undo
sudo sysctl -w kernel.perf_event_paranoid=2 kernel.kptr_restrict=1
```

With paranoid 1 a user may profile the kernel part of their own processes, so `perf stat` then
also counts `instructions:k`; the script still records `cycles:u` only, so for kernel functions
change `-e cycles:u` to `-e cycles` in `perf_record` for that run. Softirqs that run on the core but
outside our threads are seen only by the system-wide `-a -C 2` above.

## Reproducing

```
./scripts/dev.sh profile --record --reps 3     # three to five minutes, under the build lock
./scripts/dev.sh profile --smoke               # one short repetition: checks that it all works
python3 scripts/profile.py selftest            # the grouping rules on a fixed smaps text
```

The floor alone:

```
.bin/floor 127.0.0.1:7979 &
.bin/loadgen run 127.0.0.1:7979 --scenario state-304 --conns 2 --requests 200   # ok=200 resp_bytes=60
```

It is a bound, not a design: a client that connects and says nothing blocks it for ever, its
listen backlog is the standard library's 128 (the server's is 4,096), and it answers everything
with the same bytes.
