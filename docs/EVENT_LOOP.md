# The event loop

`src/event_loop.rs` serves many connections from one thread, and hands the few requests that may
wait (a registration's fsync, a log-in's password hash) to two helper threads (`src/helpers.rs`,
section "Helper threads" below). `LOOPS` such loops run side by side, one per core by default,
sharing one listening socket (section "Several loops"). It is the only way the server serves
connections: the pool of 16 blocking worker threads it replaced stayed beside it (`IO=threads`)
until the two were compared, and was removed then (#32, section "Before and after").

Until the section "Several loops", everything is said of one loop; each of several does exactly the
same with its own connections.

## Why

A blocking server has a thread sleep inside `read` on one socket. In the thread pool this program
had before (16 workers, removed in #32), sixteen clients that connect and send nothing held all
sixteen workers, and the next real client waited 2.6 s (docs/BASELINE.md). The
loop sleeps inside `epoll_wait` on all sockets at once and the kernel wakes it only for sockets that
have something to do, so a silent connection costs one slot of the connection table (88 B,
`src/conns.rs`) and a descriptor, not a thread. Measured by `test/conns.py`: with 32 silent
connections a registration gets its 201 in about a millisecond, and with 5,000 silent connections
`GET /api/state` still answers in about a millisecond, for 520 kB more resident memory.

## What epoll answers

`epoll_wait` returns the list of watched sockets that are ready: readable (data, or the client
closed), writable (room in the send buffer), or failed (error or hang-up, reported whatever was
asked for). Each socket is added with a *token*, a number the loop chooses; the loop's token is the
connection's slot index plus the slot's generation, so an event for a connection closed a moment ago
finds nothing even when a new connection already lives in the same slot.

**Level-triggered**, on purpose. The kernel reports a socket on every `epoll_wait` for as long as it
is ready. The loop can therefore read once per wake-up and never lose an event: whatever it did not
read is reported again. (Edge-triggered reports only the change, and a read forgotten once leaves a
connection hanging for ever.) The price: the interest must match the state. A connection that is not
being read must not be watched for "readable", or `epoll_wait` returns at once, for ever
(`interest` in the code). The listener is level-triggered too, which is why running out of
descriptors needs the one pause of the loop (below).

## The states of a connection

```
accept -> Reading --request complete--> answer ----------> write --all sent--> close
            |  |  \                                       ^     \--would block--> Writing --all sent--> close
            |  |   \--needs a helper--> Handling --answer--/
            |  |                           \--error or hang-up--> close
            |   \--request invalid--> fixed error answer, shut down our side -> Draining -> close
            \--client closed, error or deadline--> close
```

- **Reading.** Right after `accept` the loop tries to read at once: most clients send the request
  together with the end of the handshake. A request that is answered then never touches epoll, and
  the whole connection is `accept4`, `recvfrom`, `sendto`, `close`. Only when nothing is there yet
  is the socket added to epoll. One read per wake-up goes into the loop's one buffer of 6,144 B. A
  request that arrives whole (nearly all) is parsed and answered straight from that buffer. A
  *short read*, a request in pieces, is copied into a buffer of its own connection (the only
  allocation of the loop, and only then) and parsed again from its start after every piece.
- **Answering** calls `http::answer_prepared`, else `http::answer_dynamic` (src/http.rs). The
  first write is tried at once, without waiting for "writable": a new connection's send buffer is
  empty, and the first write took 2.6 MB on loopback, so nearly every answer leaves in one call.
- **Writing.** A *short write* is normal on a non-blocking socket: the kernel took what fitted, the
  loop tries the rest at once, and only "would block" makes it wait. Then the rest is kept (a
  prepared answer by sharing its bytes, anything else by one copy), the socket is watched for
  "writable", and each write the client accepts gives it another deadline.
- **Draining.** For an invalid request (400, 413, 431, ...) the client may still be sending. Closing
  a socket with unread input makes the kernel send a reset, which can destroy the answer on its way.
  So the loop sends the fixed answer, shuts down its sending side, and reads and throws away until
  the client closes or the deadline passes.
- **Handling.** A helper thread is building the answer (next section). The connection has no
  deadline and is watched for nothing; an error or a hang-up is still reported and closes it.

## Deadlines

`DEADLINE_SECS = 5`. The whole request must arrive within 5 s of `accept`; data that arrives in
pieces does not extend it, so a client that sends one byte per second is closed at the same moment
as a silent one. The clock is whole seconds since start, read once per wake-up and rounded down, so
the deadline is set one second further and a connection is closed between 5 and 6 s, never sooner.

Every connection waits the same 5 s, so appending each new deadline to the back of a linked list
keeps the list sorted. The timer only ever looks at its front: `epoll_wait` sleeps exactly until the
front's deadline, and after waking the loop closes every connection at the front whose deadline has
passed. With no connection at all it sleeps without a timeout, so an idle server does not wake up.

One more moment is due without any request: the moment the last race closes and the public state
becomes final (docs/STATE-PROTOCOL.md, "The final state"). Loop 0 alone, and only until then, also
sleeps at most until that moment (in whole seconds of `date::now`, at most `FINAL_WAIT_SECS` ahead,
so an idle server wakes once an hour before it) and calls `App::close_if_due` after every wake-up.
The first call at or after the moment republishes the prepared set once with the FINAL flag; with
several loops the other loops never look, and the flag inside `App`, read again under the state
lock, would keep a second caller from publishing twice. Once final, loop 0 checks one atomic flag
per wake-up and sleeps without a timeout again.

## A full table, and no descriptors left

At most `MAX_CONNS` connections (default 16,384). At start the soft descriptor limit is raised to
`MAX_CONNS + 64` if the hard limit allows; otherwise the table is made smaller (a limit of 128 or
less keeps half of it spare). One line says the result:
`Connections: at most <n> at a time (descriptor limit <m>)`.

When the table is full, a new connection closes the oldest one that has not yet sent a whole
request: whoever holds a slot without asking for anything loses it first. If every connection is
already being answered, the new one is closed at once. If `accept` itself fails (out of descriptors
or memory), the loop closes the oldest such connection to free a descriptor; if there is none, it
pauses for 10 ms, because the connection stays in the kernel's queue and a level-triggered listener
would otherwise wake the loop at once, for ever.

So that one client cannot use this rule to push everybody else out, a peer that already holds 64
connections of the loop is closed at once, before it takes a place, and evicts nobody (the trusted
proxy is exempt; [HTTP.md](HTTP.md), "Open connections per client").

Up to `ACCEPT_BATCH = 64` connections are taken per wake-up, stopping when `accept` says nobody is
waiting; the rest are reported again, so connections already in the table are not starved.

## Helper threads

One log-in hashes its password for about half a second of CPU, and one registration waits for the
disk to confirm the journal write (`fdatasync`). Done on the loop thread, either would make every
other visitor wait behind it. So the loop hands exactly that work to two helper threads
(`src/helpers.rs`) and goes on answering.

```
 loop thread                                         helper-0 / helper-1
 request complete, router::needs_helper says yes
 Job { token, request bytes, mailbox } --queue, at most 1,024--> recv
 state Handling: no deadline, interest 0                         parse again, http::answer_dynamic
 ... serves everybody else ...                                   (the fsync or the hash happens here)
                                    <--mailbox.put(token, answer)-- push to a locked list,
                                                                    write 1 to the eventfd
 epoll_wait: the eventfd (token MAX - 1) is readable
 take_all: reset the eventfd, swap the list out
 token still a live connection in Handling? write the answer : drop it
```

**Which requests leave the loop.** Every request that calls into `App`: registering, cancelling,
`/api/mine` and its receipt, the lookup, and every account endpoint. `router::needs_helper` is the
one place where a route is classified, and its unit test lists every route of the API table. The
rule is about behaviour: a registration holds the state write lock across its fsync, a sign-up or a
log-in hashes a password, and even the requests that only read (`/api/mine`, the lookup) take the
state read lock, which waits while a registration holds the write lock. What stays on the loop is
what is prepared or merely chosen: the page, the state, `/s`, `/s/<N>`, and the fixed 404 and 405
answers (a flood of unknown paths must not fill the helpers' queue). A prepared answer never
touches the helpers: no hand-off, no extra system call, no allocation.

**What travels, and who owns it.** The job owns a copy of the request's bytes, moved into it: the
loop's read buffer is reused for the next connection at once, and a request that came in pieces
gives its own buffer away (`mem::take`). The helper parses those bytes again (about a microsecond,
next to milliseconds of work) and builds the whole answer into a buffer it owns, which it hands to
the mailbox. The socket never leaves the loop's table: only the loop reads and writes sockets, so
no socket is ever shared between threads. `App` is shared through an `Arc` and guarded by its own
locks, which were made for many threads.

**How the answer gets back.** The mailbox is a list behind a mutex plus an `eventfd`
(`sys::Waker`), which the loop watches with epoll like a socket. A helper pushes `(token, answer)`
and then writes 1 to the eventfd, which makes it readable and wakes `epoll_wait`. The loop resets
the eventfd first and then swaps the whole list out, so the lock is held for a pointer swap and
never while writing to a socket, and an answer put after the reset wakes the loop again. Each
answer is then written exactly like an inline one: at once, and only if the client's buffer is
full does the connection move to Writing and wait for "writable" with a deadline.

**A client that leaves meanwhile.** With interest 0 the loop does not read it, but the kernel still
reports an error or a hang-up whatever the interest, and the loop closes the connection. A client
that only half-closes is found out when the answer is written. When the answer arrives, its token
finds nothing: the slot's generation moved on when the connection closed, even if a new connection
now lives in the same slot. The answer is dropped. What the request changed stays changed, so a
registration that is in the journal stays there; the client simply did not hear about it (it can
ask with `/api/lookup`). Interest 0 is essential: with "readable" left on, a client that closes or
sends more would wake the loop at once, for ever (level-triggered).

**A full queue.** The queue is a list under a mutex (`VecDeque`), with a condition variable on
which an idle helper sleeps; `submit` takes the lock only to push, and never waits for a helper.
When 1,024 jobs already wait (and both helpers are busy), the loop answers at once with
`503 {"error":"busy"}` and `Retry-After: 1`, instead of letting the list grow without end. 1,024
log-ins are about eight minutes of hashing: nobody waiting at the back of such a queue would still
be there. The page shows its generic error text for the code `busy`. (`std::sync::mpsc::sync_channel`
would do the same, but it reserves room for all 1,024 jobs at start, 48 kB that an idle server
never uses, and it made the executable 13 kB larger; the list grows only while jobs really wait.)

**Why two helpers, not one or sixteen.** The work that waits is of two kinds, and each already has a
gate of its own in the store: password hashes run one at a time (`hash_gate`, so a burst of log-ins
cannot take every core), and journal writes run one at a time (the state write lock held across
the fsync, which is what keeps exactly the free places given out). With one helper, a registration
would queue behind a log-in's half second of hashing. With two, one can hash while the other writes
to the disk. A third would only wait at one of the two gates, costing a stack and a thread for
nothing. (A burst of log-ins can still occupy both, one hashing and one waiting at the gate; then a
registration waits for a hash, but the loop and every prepared answer do not.)

**Panics.** A helper catches a panic of its handler, puts the fixed 500 in the mailbox (a missing
answer would hold the connection in Handling for ever, since it has no deadline) and carries on; if
the panic left a lock of `App` poisoned, it then stops the server (`abort`) so that a restart
replays the journal: the rule of `helpers::stop_if_poisoned` ("Panics" below).

**Several loops (#31).** `Helpers` is not tied to one loop. Each loop has its own `Mailbox` (made
by `main`, in `event_loop::Loops`) and registers its eventfd in its own epoll; every job carries the
mailbox of the loop it came from (`Job::reply_to`). All loops therefore share the same two helpers
and the same queue, and an answer always goes back to the loop that holds the socket.

**What the guarantees become.** Registrations keep theirs, because the store did not change: the
state write lock still covers the check for a free place, the journal write and the fsync
together, so of many simultaneous requests exactly the free places are given out, and the helper
builds the 201 only after `fdatasync` returned, so a 201 still means the record is on disk.

Problems are counted, not printed per connection (a terminal write can block): one line on standard
error at most once per second says how many accepts failed, connections were refused, handlers
panicked and requests were answered `busy` because the helpers' queue was full.

## Shutdown

SIGTERM (`systemctl stop`, `kill`, `deploy/deploy.sh` restarting the service) and SIGINT (Ctrl+C)
used to kill the process wherever it was: a response half sent, a log-in waiting for its hash. Now
the server stops in the order a network service should: refuse new work, finish the work already
accepted within a bound, exit with status 0. The data needs nothing at that moment (a registration
is written and fsynced before its 201 is sent, #121), so this is about the visitor who is in the
middle of a request during a restart, and about an exit status that systemd reads as a clean stop.

**Why there is no signal handler.** A signal normally interrupts the program at an arbitrary
instruction and runs a handler right there: maybe in the middle of `malloc`, with a lock of the
allocator or of `App` held, or halfway through changing the connection table. The handler cannot
know, so it may call almost nothing (only the short list of async-signal-safe functions, not
`malloc`, not `println!`, not a mutex); in practice it can only set a flag or write a byte
somewhere, and the program must then notice that later. There are three common ways to bring such
a signal into an epoll loop:

| Way | How the loop learns of the signal | What must be got right |
|---|---|---|
| self-pipe | a handler writes one byte into a pipe that epoll watches | a handler (`sigaction`), saving `errno` in it, a non-blocking pipe, `EINTR` everywhere |
| eventfd | the same, with an eventfd instead of a pipe (`sys::Waker`) | the same handler |
| **signalfd** (chosen) | the kernel itself makes a descriptor readable | block the signals in every thread before any is started |

The signalfd is the simplest to explain because no code of ours runs at an arbitrary moment at
all. `sys::watch_signals` blocks SIGINT and SIGTERM (`pthread_sigmask`): a blocked signal is not
delivered, it waits in the kernel as "pending". The signalfd (`signalfd`) is a descriptor that is
readable while one of those signals is pending, and reading it takes the signal off the list. The
loop adds it to epoll with `TOKEN_SIGNAL = u64::MAX - 2`, so "please stop" arrives in the same
`epoll_wait` as network events and is handled between two of them, where every connection is in a
known state. The one trap: the blocked set belongs to each thread and a new thread inherits it, so
`main` calls `watch_signals` before `Helpers::start`. A helper started earlier would keep the
default action, the kernel may hand a process-wide signal to any thread that does not block it,
and the process would die as before.

**From the signal to the exit, step by step.**

1. The kernel finds SIGTERM blocked in every thread, keeps it pending, and the signalfd becomes
   readable. Nothing is interrupted; `epoll_wait` simply returns with `TOKEN_SIGNAL` among its
   events.
2. `on_signal` reads the record (`Signals::drain`), so the level-triggered descriptor is not
   reported again, and the grace period starts: `GRACE_SECS = 2`. With several loops, only loop 0
   watches the signalfd; it tells the others ("Several loops" below), and each of them takes the
   steps 3 to 6 for its own connections.
3. The listener is removed from epoll and closed. From now on the kernel answers every new
   connection with a reset (`ECONNREFUSED` for the client), and also resets the few that finished
   their handshake but were never accepted. A client learns at once to come back, instead of
   waiting for an answer that would never come. An event for the listener later in the same round
   finds no listener and is ignored.
4. Every connection that has sent nothing (state Reading, nothing received) is closed: nobody is
   waiting for an answer there. Before that each gets one last read, for a request that arrived in
   this very round; one that is now partly received stays, one that is complete is answered or
   handed to a helper.
5. The loop goes on as usual for what is left: a request partly received (it may still finish and
   be answered), one with a helper thread (a registration being written gets its 201, a log-in its
   answer), an answer being written or drained. Nothing new can arrive, and `epoll_wait` sleeps at
   most until the end of the grace period (a connection with a helper has no deadline of its own).
6. The loop ends when no connection is left, or when the 2 s are over: a client that sends half a
   request and then nothing cannot hold the server longer. Its connection, and any other still
   open, is closed as the loop is dropped. A **second signal** ends the grace period at once
   (step 6 comes on the next check, without waiting).
7. `run` returns what it counted, and `main`, once every loop has returned, prints
   `loop <i>: <n> connections` for each loop (connections accepted since start) and
   `Shutting down: <n> requests were in flight, <m> finished` for all of them together; "finished"
   counts every connection that ended during the grace period, answered or closed by its client.
8. `main` calls `Helpers::finish`: the queue is closed, jobs no helper has started are dropped
   (their connections are already closed, so nobody waits for them, and they changed nothing), and
   each helper finishes the one job it is running, at most one fsync or one password hash (about
   half a second). Waiting for a full queue of 1,024 log-ins would take minutes.
9. Now no other thread exists and nothing touches `App`. `main` returns `Ok(())`: the last `App` is
   dropped, the data folder is closed and its lock released (the kernel would release it at exit
   in any case), and the exit status is 0. A new server can open the same folder at once and
   replays every acknowledged registration.

The exit status matters to systemd (`deploy/guest/d2.service`): status 0 after SIGTERM is a clean
stop, `TimeoutStopSec=10` is never reached (2 s, plus at most one running helper job), and
`Restart=on-failure` does not count it as a failure. The longest a restart can now keep the site
away is the grace period, and only when a client holds a request open; an idle server exits in
milliseconds.

**What it costs** (`strace -f` of an idle server from SIGTERM to the exit, measured for #30): 23
system calls. The loop thread makes 11: the `epoll_wait` that returns with the signal, two `read`s
of the signalfd (the record, then "nothing more"), `epoll_ctl` and `close` for the listener, the
`write` of the shutdown line, three `close`s (epoll, signalfd, the mailbox's eventfd), the `futex`
that wakes both helpers and the `futex` that waits for them to end, then `exit_group(0)`. Each
helper makes 5 to leave its thread, and the one that drops the last `App` 2 more `close`s, of the
journal and the data folder (whose lock goes with it). The executable grew by 5,832 B
(705,712 -> 711,544 B), within the limit of `scripts/footprint.budget`.

**The checks** (`test/conns.py`, section "shutdown", each on a server of its own): an idle server
exits 0 within 1 s of SIGTERM and of SIGINT and prints the shutdown line; a silent connection is
closed within 0.5 s of the signal; with a half-sent request holding the server open, a connection
0.2 s after the signal is refused, and the half-sent request, completed after the signal, gets its
whole 200; a log-in that is with a helper at the signal gets its whole answer; a request never
completed holds the server for no more than the grace period (exit 0 between 1.5 and 4 s); a
second signal ends it at once; a registration sent right before SIGTERM gets its 201, and a server
started on the same folder right after the exit opens it and lists the start number.

## Several loops

One loop uses one core. On the one-core reference machine that is everything, but the development
laptop has 16, and there the thread pool of the time (16 workers, removed in #32) answered about
twice as many requests as one loop (maintainer's measurement, #31): fifteen cores stood idle. So `LOOPS` loops run side by side, each
on a thread of its own: loop 0 on the main thread, loops 1 to n-1 on threads named `loop-1`, ...
with a 256 KB stack. This is how nginx is built: one worker per core, sharing the listening socket.

### Settings

`LOOPS` sets the number; the default is `std::thread::available_parallelism()`, the cores this
process may run on (it counts the CPU affinity set with `taskset` and a cgroup quota too): 1 on the
reference machine, so it runs exactly what it ran before, and 16 on the laptop (why this default:
"The default number of loops" below). For a measurement
the number is set explicitly, so the load generator keeps cores of its own, for example
`LOOPS=4 taskset -c 0-3 ./.bin/server` and the load generator on the other cores. A value that is not
a whole number from 1 to 256 stops the server with exit code 2. The server prints
`Event loops: <n> (LOOPS)` at start.

The footprint (`scripts/footprint.py`) and the counters (`scripts/harness.py`) start the server with
`LOOPS=1`, so their numbers and the budget of `scripts/footprint.budget` are the same on the laptop
and on a CI runner with fewer cores; a default that follows the core count would make `proc.threads`
and `proc.rss_anon` differ from one machine to the next. `LOOPS=4 ./scripts/dev.sh counters`
measures four. `test/e2e.py` passes `LOOPS` on when it is set, and `test/conns.py` runs every one of
its sections with `LOOPS=1` and again with `LOOPS=4`.

### The default number of loops

The default stays one loop per core the process may run on. The evidence is the maintainer's
indicative comparison recorded on #32 (the development laptop, 16 logical cores, the load generator
on the same machine, 64 connections, 4 s per run, two rounds; not the final benchmark):

| Loops | `state-304` requests/s | p99 | page requests/s | p99 |
|---|---|---|---|---|
| one per core (16) | 72,000 to 85,000 | 6.4 to 7.7 ms | 66,000 to 78,000 | 7.6 to 8.4 ms |
| 8 | 72,000 to 83,000 | 6.0 ms | 64,000 to 72,000 | 3.1 to 5.6 ms |
| 4 | 62,000 to 73,000 | 2.1 to 2.4 ms | 57,000 to 66,000 | 2.1 to 2.4 ms |
| 2 | 50,000 to 53,000 | 1.4 to 1.6 ms | 47,000 to 50,000 | 1.6 ms |
| 1 | 27,000 to 31,000 | 2.7 to 3.4 ms | 33,000 | 2.6 ms |
| (the pool of 16 workers, for comparison) | 71,000 to 77,000 | 2.0 ms | 65,000 to 76,000 | 2.0 to 2.4 ms |

Pinned to one core, the shape of the reference machine, one loop and the pool both answered about
30,000 requests/s, the loop with the better 99th percentile (3 ms against 5 ms).

Why one per core, and not a fixed number:

- **Throughput grows with the loops up to the cores.** Fewer loops than cores leave cores idle: 4
  loops answered about a sixth less than 16, 1 loop about a third. A server that owns its machine
  should use all of it.
- **The 99th percentile that is worse with one loop per core is a cost of sharing the cores.** In
  that row 16 loops and the load generator's 64 connections compete for the same 16 cores, so a
  loop is sometimes descheduled with connections it has already accepted, and those wait for it.
  With 4 loops the load generator has twelve cores to itself and the loops are never pushed off
  theirs. On a machine where the server runs alone (the guest it is deployed on, the final
  benchmark with isolated resources) there is no one to compete with.
- **When the server must share, the default follows the share.** `available_parallelism` counts
  the CPU affinity and a cgroup quota, so `taskset -c 0-3 ./.bin/server`, or `CPUAffinity=` or
  `CPUQuota=` in a systemd unit, gives 4 loops without setting `LOOPS`: exactly the 4-loop row,
  with its 2 ms 99th percentile. `LOOPS` remains for the case where the two should differ.
- **On the one-core reference machine the default is 1**, which is the measured best there.
- **A fixed number would be a guess tuned to this laptop.** 4 would leave cores idle on a larger
  machine, and on a two-core guest it would run four loops on two cores: the oversubscription that
  costs the 99th percentile above.

Each loop beyond the first costs about 26 kB and two descriptors ("What it costs" below), which
does not change the choice. The numbers that must not depend on the machine (`scripts/footprint.py`,
`scripts/harness.py` and so `./scripts/dev.sh counters`) set `LOOPS=1` themselves, and
`test/conns.py` runs with `LOOPS=1` and `LOOPS=4`, so no check or budget sees the default.

### How several threads accept on one port

There are two ways, and the kernel behaves differently in each.

**One listening socket, watched by every loop (chosen).** `main` binds one socket, as before, and
every loop adds the same descriptor to its own epoll instance. The kernel keeps one queue of
finished handshakes for it, and `accept` takes one connection off that queue under the socket's
lock, so two loops that call `accept` at the same moment can never get the same connection: one gets
it, the other hears "nobody is waiting" (`EAGAIN`).

The question is who is woken. Each epoll instance that watches the socket hangs one entry on the
socket's wait queue, and a new connection calls those entries. Without more, every loop sleeping in
`epoll_wait` wakes up, all of them call `accept`, one wins and the others go back to sleep having
done nothing: the **thundering herd**, 15 wasted wake-ups, 15 `accept4` and 15 `epoll_wait` per
connection with 16 loops. So the listener is added with `EPOLLEXCLUSIVE` (`sys::Epoll::add_shared`,
Linux 4.5 and later). Then the entries are exclusive: the kernel walks the wait queue and stops after
the first epoll instance that has a thread sleeping in `epoll_wait` (`ep_poll_callback` in
`fs/eventpoll.c` counts the wake-up only then). An instance whose loop is busy still has the
listener put on its ready list, but does not count, so the connection goes to a loop that is idle,
and the busy one, when it next calls `epoll_wait`, finds the listener ready and tries `accept` too.

That last point is the herd that is left, and it is small. With one client sending one request
after another, a loop that is between its last `accept` and its next `epoll_wait` when the next
connection arrives has the listener on its ready list, and a second loop is woken for the same
connection; one of the two finds the queue empty. `./scripts/dev.sh counters` measures 6.0 system
calls per request with `LOOPS=1`, the same as before, and 7.4 (`state-304`) and 7.1 (the page) with
`LOOPS=4`, the extra being 0.6 to 0.7 `accept4` and `epoll_wait`: at most one useless wake-up per
loop that was busy, never one per loop and connection. Under load every loop is busy, a woken loop
always finds connections waiting, and the batch of up to 64 accepts shares one `epoll_wait`.

**One socket per loop with `SO_REUSEPORT` (rejected).** Each loop creates, binds and listens on a
socket of its own, all on the same port. The kernel then has one queue per socket, picks the socket
for each new connection by hashing the connection's addresses and ports, and wakes only that
socket's loop: no herd at all. But `std` cannot set the option before `bind`, so the socket would be
created by hand (`socket`, `setsockopt`, `bind`, `listen`, and the `sockaddr_in` and `sockaddr_in6`
layouts in unsafe code). The hash does not look at how busy a loop is: a connection waits in the
queue of a busy loop while another loop is idle. And when a socket is closed, the connections
waiting in its queue are reset, which at a shutdown or restart loses clients the shared queue keeps.

What this choice means in practice: under light load one loop takes most connections, because an
idle loop is woken first and the first loop to register is first in the wait queue (in the check
below: 1,728, 227, 747 and 299 connections of 3,001). That is expected and harmless here, because a
connection lives for one request. Under load the work spreads by itself: a connection goes to
whichever loop is waiting.

### What the loops share, and why that is safe

- **The listening socket**, as an `Arc<TcpListener>`: each loop holds a clone, and `main` keeps
  none. `accept` is a system call, and the kernel hands each connection to exactly one caller.
  Holding its own clone until its own shutdown step means the descriptor number stays the
  listener's for as long as the loop might use it (once the last clone is dropped, the number could
  be given to a new file).
- **`App`**, through an `Arc`. The prepared responses:
  each loop has its own `prepared::Reader`, its own pointer to the published set. A request reads
  one shared counter (the generation) and, only when it changed, takes the mutex for a pointer
  copy. A set is never changed after it is published, so any number of loops can read it at once.
  Everything else in the store sits behind its own locks (the state lock, the password hash gate),
  which were made for many threads, and the guarantees of registrations do not change: the state
  write lock still covers the check for a free place, the journal write and the fsync.
- **The helpers**: one queue under a mutex; every job carries the mailbox of its loop.
- **`event_loop::Loops`**, made once by `main`: every loop's mailbox (each with its own lock), the
  count of open connections of all loops (an atomic number), the number of signals loop 0 has read,
  and how many loops have finished their shutdown (both atomic numbers).

What is **not** shared: each loop's epoll instance, connection table, deadline queue, 6,144 B read
buffer, output buffer, `Reader`, list of finished answers, clock, counters and table of read
buckets (the rate limit of reads, 48 KB; why reads are counted per loop and writes are not:
[HTTP.md](HTTP.md), "Rate limits") and count of open connections per client (16 KB, inside the
connection table). No connection is behind a lock, because only one thread ever
touches it.

### The life of a connection

A connection belongs to the loop whose `accept` returned it, for its whole life. That loop puts it
in its own table, adds its socket to its own epoll instance (and to no other, so no other loop ever
hears of it), reads and writes it, and closes it. A request that goes to a helper carries that
loop's mailbox and the connection's token, which only means something in that loop's table, so the
answer comes back to the same loop. A connection never moves between loops: there is nothing to
hand over, and nothing to lock.

### The connection limit with several loops

`MAX_CONNS` is the limit of all loops together, as the descriptor limit is the process's: a loop
reserves one place in the shared count before it keeps a new connection (`take_place`, one
`fetch_add`, so two loops cannot both take the last place), and gives the places of the
connections it closed back once per round (`release_places`). The count is never below the number
of connections really open, so the total never exceeds the limit. When every place is taken, the
loop that accepted the newcomer closes the oldest connection **of its own table** that has not sent
a whole request, since a loop touches no other table; if it has none, the newcomer is closed. With
one loop this is exactly the rule above; with several, "oldest" means the oldest of that loop.
(Splitting the limit into a fixed `MAX_CONNS / LOOPS` per loop was the other choice: but
connections are not spread evenly, and a flood of silent connections that lands on one loop would
then be evicted at a quarter of the limit while descriptors are free.) The price is the only write
to memory shared between loops on an ordinary request: one `fetch_add` and one `fetch_sub` per
connection.

Each loop needs two descriptors of its own (its epoll instance and its mailbox's eventfd), so the
descriptor limit asked for at start counts them. Under a tiny limit the loops may take at most an
eighth of it and fewer loops run than `LOOPS` asks (a test that leaves the server 40 descriptors
gets 2 loops; 16 would hold 32 of them and no connection could be accepted).

### Shutdown with several loops

Only loop 0 watches the signalfd. On a signal it adds one to the shared count of signals and writes
to the eventfd of every other loop's mailbox. Each loop, right after its `epoll_wait` returns and
before it looks at any event, compares that count with the last one it acted on: the first signal
starts its shutdown (the steps of "Shutdown" for its own connections), a second one ends its grace
period at once. Each loop removes the listener from its epoll and drops its clone; the socket is
closed when the last loop has done so, microseconds after the signal, because every loop is woken.
(Removing it from epoll first matters: other loops' clones keep the socket open, so dropping one
clone alone would not remove the entry.)

Loops 1 to n-1 return as soon as their own part is over, and say so to loop 0 (a shared count, and a
write to loop 0's mailbox). Loop 0 returns only when all of them have: it holds the signalfd, and a
second signal must still reach a loop that is waiting for a slow client. Then `main` joins the
threads, prints one line per loop and the total, and finishes the helpers.

### What it costs

| `LOOPS` | threads | `RssAnon` after start |
|---|---|---|
| 1 | 3 | 300 kB |
| 2 | 4 | 324 kB |
| 4 | 6 | 384 to 388 kB |
| 8 | 10 | 492 to 500 kB |
| 16 | 18 | 692 to 696 kB |

Measured for #31, three starts each. Every loop beyond the first adds about 26 kB: its read buffer
(6,144 B), output buffer (4 KB), epoll event array (3 KB), the part of its stack it touched, and the
memory glibc's allocator sets up for each new thread that allocates. A prepared answer still
allocates nothing on any loop (`a_prepared_answer_on_the_loop_allocates_nothing`). The executable
grew by 26,872 B (711,544 -> 738,416 B): `std`'s `available_parallelism`, which reads the cgroup
files to find a CPU quota (4,158 B under its own names; what is inlined into `main` cannot be told
apart), the start and join of the loop threads, and the shared shutdown.

### The checks

`test/conns.py` runs all of its sections, the silent connections (5,000 of them), the helpers, the
deadlines, the full table and every shutdown check, once with `LOOPS=1` and once with `LOOPS=4`. With
several loops the full-table check counts the connections closed over all 300 (exactly 100) instead
of naming the first 100, for the reason above. The last section, "four loops share the work and lose
nothing", proves the spreading by counting, not by timing: the server is stopped (SIGSTOP) while
1,000 clients connect and send a request. The kernel completes the handshakes and queues them, and
since no loop is sleeping in `epoll_wait`, `EPOLLEXCLUSIVE` has nobody to choose: the listener is put
on the ready list of all four epoll instances. After SIGCONT all four loops run against a queue far
longer than one batch of 64, so each accepts some. Then 8 client threads send 2,000 more requests.
Every request must get its 200, the server must run 6 threads, and after SIGTERM the four
`loop <i>: <n> connections` lines must each be above zero and add up to at least the 3,000
connections made.

## Panics

A panic while one connection is handled is caught around that connection (`advance_guarded`): it
gets the fixed 500 if nothing was sent to it yet and is closed. If the panic left a lock of the
shared state poisoned, the server stops (`abort`, in `helpers::stop_if_poisoned`, the one place the
rule is written) and a restart replays the journal. Without the catch, a panic would end the loop thread, which is the whole server. A panic
on a helper thread follows the same rule ("Helper threads" above). A panic that escaped this catch
on one of several loops, or a failure of epoll itself, ends the process (`main`), rather than let
the server go on with one loop fewer.

The checks: a helper whose job panics with no lock held answers 500 and serves the next job
(`helpers::tests::a_panicking_job_still_answers`); a helper job that panics while it holds the state
lock, after writing a journal line, ends a child process with SIGABRT and the fatal line, and a
restart on the same folder brings back every acknowledged registration
(`store::tests::a_panic_under_a_lock_stops_the_server_and_the_journal_brings_it_back`). The loop's
catch is the same three lines around `advance`; nothing in the server can make a loop's request
panic on purpose, so it has no test of its own.

## The constants

| Constant | Value | Where |
|---|---|---|
| `DEADLINE_SECS` | 5 | `src/event_loop.rs` |
| `ACCEPT_BATCH` | 64 | `src/event_loop.rs` |
| `TOKEN_LISTENER` | `u64::MAX` | `src/event_loop.rs` |
| `TOKEN_WAKER` | `u64::MAX - 1`: the mailbox's eventfd | `src/event_loop.rs` |
| `TOKEN_SIGNAL` | `u64::MAX - 2`: the signalfd | `src/event_loop.rs` |
| `GRACE_SECS` | 2: how long requests in flight may finish after a signal | `src/event_loop.rs` |
| `FINAL_WAIT_SECS` | 3,600: the longest loop 0 sleeps while it waits for the final moment | `src/event_loop.rs` |
| `LOOPS` | event loops; default `available_parallelism()`, one per core ("The default number of loops") (environment variable) | `src/main.rs` |
| `MAX_LOOPS` | 256: the most `LOOPS` may ask for | `src/main.rs` |
| `LOOP_STACK` | 256 KB: the stack of `loop-1`, `loop-2`, ... (loop 0 is the main thread) | `src/main.rs` |
| `HELPERS` | 2 threads, `helper-0` and `helper-1`, 256 KB stack each | `src/helpers.rs` |
| `QUEUE` | 1,024 jobs waiting for a helper; beyond that `503 busy` | `src/helpers.rs` |
| `REQUEST_BUFFER` | 6,144 B | `src/request.rs` |
| `MAX_CONNS` | 16,384, for all loops together (environment variable) | `src/main.rs` |
| spare descriptors | 64, plus 2 per loop | `src/main.rs` |

## Before and after (#32)

Until #32 the program held both designs: the event loop, and the pool of 16 blocking worker threads
it replaced (`IO=threads`, `src/pool.rs`), so that the two could be measured in the same build under
the same conditions. The comparison is recorded in the comment of #32; the pool was not faster
anywhere it was measured, so it was removed. The commit before the removal is tagged
`both-io-paths`, should the final benchmark ever say otherwise. The right-hand column is history:
it describes code that no longer exists.

| | Event loop (now) | Thread pool (until #32) |
|---|---|---|
| connections being served at once | up to `MAX_CONNS` (16,384), every one of them read | 16, one per worker; the rest wait in a channel |
| a registration behind silent clients (`test/conns.py`; #32 comment) | 201 in about 0.001 s behind 32 | 5.8 s behind 32; 2.6 s behind 16 (docs/BASELINE.md) |
| threads | 3 with `LOOPS=1` (the loop and two helpers), `LOOPS` + 2 in general | 17 (main + 16 workers) |
| `RssAnon` after start (`footprint`, `LOOPS=1`) | 360 to 364 kB (the same as with both paths in the program) | 596 kB (measured for #28) |
| server memory per silent connection (`footprint conn`, 10,000 connections) | 97 B, every one being read | 48 B, a queue entry; only 16 are being read |
| listen backlog | 4,096 (`BACKLOG`, capped by `somaxconn`) | the same socket, 4,096 (`std`'s 128 at docs/BASELINE.md) |
| system calls per prepared request (`./scripts/dev.sh counters`) | 6.0 | 10.0 (four `futex` to hand over and wake a worker, two `setsockopt` for its timeouts) |
| system calls of one registration (`strace -f -c`, difference of two runs) | 16 (10 before the helpers of #29) | |
| system calls of one log-in (the same) | 13 (7 before #29) | |
| allocations of a prepared answer, whole turn of the loop included | 0 | 0 (the worker) |
| deadline for a whole request | 5 s, closed between 5 and 6 s (`DEADLINE_SECS`) | 3 s once a worker took the connection (`REQUEST_DEADLINE`) |
| SIGTERM, SIGINT | stops accepting, lets requests under way finish for at most 2 s, exits 0 ("Shutdown") | killed at once, whatever it was doing |
| executable (`footprint`, `exe.file`) | 706,336 B | 740,296 B with both paths (the commit tagged `both-io-paths`): 33,960 B more |

The six system calls a hand-off adds to a registration or a log-in: `epoll_ctl` (the connection is
added to epoll with interest 0, so that a hang-up is still seen), two `futex` (the helper is woken
from its condition variable, the queue's lock), the helper's `write` to the eventfd, and the loop's
`epoll_wait` that it ends and the `read` that resets it. Next to an fsync or half a second of
hashing they cost nothing, and a prepared answer makes none of them.

The check that proves the point is in `test/conns.py` ("four log-ins at once do not delay
readers"): one thread reads `GET /s/<version>` without a pause while four clients log in at once,
and the slowest read must take less than half of one log-in. With the helpers the slowest read took
0.002 s (one log-in 0.525 s); the same check against the server before #29 failed, its slowest read
taking 1.557 s, because every read that arrived during a hash waited for it.

## Would io_uring make this faster? (#34)

**No, not enough to pay for it: at most 7 to 12 % more requests per core, for the riskiest code
the project would contain.** Decided on #121 (D26): measure and record, do not build. This section
is the measurement and the decision.

### What io_uring is, and what it could remove

`io_uring` (`io_uring(7)`) lets a program put requests ("accept on this socket", "receive
into this buffer", ...) into a ring of memory it shares with the kernel and collect the results
from a second ring, so that many operations cost one system call, `io_uring_enter`, instead of one
each. The operations themselves are the same kernel work as the system calls they replace. So the
question is not "is io_uring fast" but "how much of one request is the crossing into the kernel
and back, rather than the work behind it?"

What the server could fold away, with the features this machine's kernel (6.18.52) has, each
checked in the liburing 2.15 manual pages installed here (`man <name>`):

| today, per request | with io_uring | source |
|---|---|---|
| `epoll_wait`, `accept4` (the connection), `accept4` (the `EAGAIN` that ends the batch) | one *multishot accept* submitted once, which posts a completion for every new connection | `io_uring_prep_multishot_accept(3)`: "available since 5.19" |
| `recvfrom`, `sendto`, `close` | one *linked chain* receive → send → close: each starts when the one before it succeeded | `io_uring_sqe_set_flags(3)` and `io_uring_enter(2)`, `IOSQE_IO_LINK` "available since 5.3"; `IORING_OP_ACCEPT` 5.5, `IORING_OP_SEND`/`RECV` 5.6, `IORING_OP_CLOSE` 5.6; `io_uring_prep_send(3)`: a linked send needs `MSG_WAITALL` |
| all of the above | one `io_uring_enter` per batch of many connections; with `IORING_SETUP_SQPOLL` none at all, because a kernel thread watches the ring | `io_uring_setup(2)`; SQPOLL unprivileged "in 5.13" |
| (no system call) | *registered buffers*: the kernel maps the program's buffers once instead of per operation | `io_uring_register_buffers(3)`: useful "in conjunction with O_DIRECT" file I/O; it removes no crossing, and for 440 bytes in and 60 out there is nothing to map |

So the most io_uring can remove is the six crossings of a request (`docs/PROFILING.md`, "Per request,
side by side"), and under full load only about four of them are paid per request at all: the loop's
`epoll_wait` and its last `accept4` are already shared by every connection of a batch.

### The measured cost of one crossing

A system call that does no work, in a loop, on the server's core (core 2), under the machine-wide
lock:

```
flock ~/.cache/d2-web-server/heavy.lock python3 scripts/profile.py syscall --reps 7
```

`getppid` and `getpgid` only read a field of the calling process, so the time is the entry, the
CPU's speculative-execution mitigations on the way in and out, and the return. 2026-12-22 23:18,
commit a1f296e, kernel 6.18.52-1-cachyos-lts, load average 1.3 (other implementers' editors and
agents, a browser; no build or load ran, the lock was held), 7 × 2,000,000 calls each:

| call | ns per call, median (lowest to highest) |
|---|---|
| `getppid` (`perf bench syscall basic`) | 513 (512 to 514) |
| `getpgid` (`perf bench syscall getpgid`) | 444 (439 to 491) |

About 0.45 to 0.5 µs per crossing, much more than the "100 ns" often quoted, because of the
mitigations this Zen 3 CPU needs (the script prints them from
`/sys/devices/system/cpu/vulnerabilities`): retpolines and always-on STIBP (Spectre v2), "Safe
RET" (SRSO), clearing CPU buffers on the way out (TSA). A different CPU or kernel, or the reference
virtual machine (docs/DEPLOYMENT.md), has a different crossing cost: run the same line there before
quoting it.

### The bound

| | per request | of the core's 29.5 to 31.5 µs | requests/s on one core |
|---|---|---|---|
| today (docs/PROFILING.md, closed 64) | | | 31,700 to 33,900 |
| the four crossings paid per request under full load, 4 × 0.44 to 0.51 µs | 1.8 to 2.1 µs | 6 to 7 % | at most 34,000 to 36,500 |
| all six crossings, 6 × 0.51 µs (the ceiling) | 3.1 µs | 10 % | at most 35,200 to 37,900 |

Assumptions, all in io_uring's favour, which is why these are upper bounds:

- Every crossing disappears and io_uring's own work costs nothing. In fact it adds some: preparing
  and completing each operation, and for a receive on a socket whose data has not arrived yet,
  arming an internal poll, which is the readiness check `epoll` does today.
- A crossing in the server costs what it costs in a tight loop of no-work calls.

What it cannot touch, from the same profile: about 11 µs of interrupt and softirq work per request
(the ten packets of the handshake, the request, the answer and the teardown), and about 14 µs of
kernel work inside the calls (the thread's 16.7 to 17.2 µs of kernel time minus its crossings):
creating the socket and its descriptor, the TCP state machine, connection tracking, tearing the
socket down. Those are the same whichever interface asks for them. Our own code in user space is
about 2 µs. **At least 26 µs of the 30 µs stays.** io_uring would lower the floor
(`src/bin/floor.rs` makes four crossings, 1.8 to 2.1 µs of its 28 µs) as much as the server.

At 5,000 requests/s, where the loop sleeps between requests, at most five crossings go (one
`io_uring_enter` remains, to sleep in): 2.2 to 2.6 µs of 36 to 38.6 µs. That load uses 18 % of the
core either way; it is not capacity.

### What building it would cost

- **Hand-written FFI in `src/sys.rs`**, the only file allowed `unsafe`. glibc has no io_uring
  functions (`nm -D /usr/lib/libc.so.6` lists none), and the rule of no crates excludes liburing, so
  the three system calls go through `syscall(2)` with their numbers (425, 426, 427,
  `/usr/include/asm/unistd_64.h`). Then by hand: `struct io_uring_params` with its two offset
  structures, the 64-byte submission entry (a structure of unions), the 16-byte completion, three
  `mmap`s of memory shared with the kernel, and the ring heads and tails read and written with
  acquire and release ordering while the kernel writes the same memory from another CPU. That is
  concurrency with the kernel through raw pointers, the hardest `unsafe` there is to explain line by
  line; the uapi header alone is 1,065 lines (`/usr/include/linux/io_uring.h`). Estimate, not
  written: 300 to 450 lines, against 89 lines of code for all of epoll today (`src/sys.rs`, the
  `Epoll` section).
- **A second event loop**, not a change to this one. epoll says "this socket is ready, you may
  read"; io_uring says "your read finished". Every buffer then belongs to the kernel while an
  operation is in flight and cannot be freed or reused before its completion arrives, deadlines
  ("Deadlines", above) become cancellations (`IORING_OP_LINK_TIMEOUT`, `IORING_OP_ASYNC_CANCEL`),
  and the helpers' eventfd and the signalfd become ring operations too. `src/event_loop.rs` is
  1,056 lines.
- **And epoll stays anyway**, so there would be two I/O paths to test, document and defend, which
  is what #32 removed (the two paths cost 33,960 B of executable then, "Before and after"). It
  stays because io_uring may be refused where the server runs:
  - the `kernel.io_uring_disabled` sysctl (0 on this laptop): 1 refuses it to unprivileged
    processes outside `kernel.io_uring_group`, 2 to everyone, `io_uring_setup()` failing with
    `EPERM` (docs.kernel.org, admin-guide/sysctl/kernel, "io_uring_disabled");
  - the default seccomp profile of Docker and containerd blocks every `io_uring_*` system call
    (github.com/moby/profiles, commit 0e2acd4, 2023-11-02, "seccomp: block io_uring_* syscalls in
    default profile");
  - and the features above need 5.19 (multishot accept) or 6.0 (multishot receive), which a
    long-term-support distribution kernel may not have.
- **SQPOLL** (no system calls at all) spends a kernel thread polling the ring. On the one-vCPU
  reference machine (docs/DEPLOYMENT.md) that thread competes for the only core the server has.

### Decision, and when to revisit it

Not built. A gain of at most 7 to 12 % per core is about the spread of the indicative throughput
runs of #32 (27,000 to 31,000 requests/s for the same loop), it would not show in a measurement
without a dedicated machine, and it costs the most difficult `unsafe` code in the project plus a
second I/O path. The cost of a request here is the connection, not the calls: keep-alive removes the
whole 28 µs floor for every request it saves (docs/PROFILING.md, "Is the server close to what the
machine can do?"), io_uring at most 2 to 3 µs of it.

Worth revisiting when both hold:

1. **The crossings are a large share of a request.** That happens when the per-connection floor
   goes, that is with keep-alive: a request on an open connection costs a receive and a send and
   no handshake or teardown, so the same two crossings become a large part of a much smaller total.
   Measure it with `./scripts/dev.sh profile` on that workload; if crossings × calls is more than
   about a quarter of the core's time per request, io_uring is worth a prototype.
2. **The machine it runs on allows it**: kernel 6.0 or later, `kernel.io_uring_disabled` 0, and no
   container seccomp profile that blocks it, checked on the deployment target, with the crossing cost
   measured there by the same line as above.
