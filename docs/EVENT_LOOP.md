# The event loop

`src/event_loop.rs` serves every connection from one thread, and hands the few requests that may
wait (a registration's fsync, a log-in's password hash) to two helper threads (`src/helpers.rs`,
section "Helper threads" below). It is the default; `IO=threads` selects the earlier pool of 16
workers (`src/pool.rs`), kept until a measured comparison decides which of the two stays (#32).

## Why

A worker of the pool sleeps inside `read` on one socket. Sixteen clients that connect and send
nothing hold all sixteen workers, and the next real client waited 2.6 s (docs/BASELINE.md). The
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
- **Answering** calls what a worker calls: `http::answer_prepared`, else `http::answer_dynamic`. The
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
locks, as it always was with the thread pool's workers.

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
replays the journal: the rule of `pool::serve_guarded`.

**Several loops (#31).** `Helpers` is not tied to one loop. Each loop makes its own `Mailbox` and
registers its eventfd in its own epoll; every job carries the mailbox of the loop it came from
(`Job::reply_to`). Several loops can therefore share the same two helpers and the same queue
without any change here: `event_loop::run` takes an `Arc<Helpers>` for that reason.

**What the guarantees become.** Registrations keep theirs, because the store did not change: the
state write lock still covers the check for a free place, the journal write and the fsync
together, so of many simultaneous requests exactly the free places are given out, and the helper
builds the 201 only after `fdatasync` returned, so a 201 still means the record is on disk.

Problems are counted, not printed per connection (a terminal write can block): one line on standard
error at most once per second says how many accepts failed, connections were refused, handlers
panicked and requests were answered `busy` because the helpers' queue was full.

## Panics

A panic while one connection is handled is caught around that connection, as in
`pool::serve_guarded`: it gets the fixed 500 if nothing was sent to it yet and is closed. If the
panic left a lock of the shared state poisoned, the server stops (`abort`) and a restart replays the
journal. Without the catch, a panic would end the loop thread, which is the whole server. A panic
on a helper thread follows the same rule ("Helper threads" above).

## The constants

| Constant | Value | Where |
|---|---|---|
| `DEADLINE_SECS` | 5 | `src/event_loop.rs` |
| `ACCEPT_BATCH` | 64 | `src/event_loop.rs` |
| `TOKEN_LISTENER` | `u64::MAX` (#30 adds `MAX - 2` for signals) | `src/event_loop.rs` |
| `TOKEN_WAKER` | `u64::MAX - 1`: the mailbox's eventfd | `src/event_loop.rs` |
| `HELPERS` | 2 threads, `helper-0` and `helper-1`, 256 KB stack each | `src/helpers.rs` |
| `QUEUE` | 1,024 jobs waiting for a helper; beyond that `503 busy` | `src/helpers.rs` |
| `REQUEST_BUFFER` | 6,144 B | `src/request.rs` |
| `MAX_CONNS` | 16,384 (environment variable) | `src/main.rs` |
| spare descriptors | 64 | `src/main.rs` |

## Numbers (deterministic, measured for #28 and again for #29)

| | Event loop | `IO=threads` |
|---|---|---|
| system calls per prepared request (`./scripts/dev.sh counters`) | 6.0 (6.0 before #29) | 10.0 |
| system calls of one registration (`strace -f -c`, difference of two runs) | 16 (10 before #29) | |
| system calls of one log-in (the same) | 13 (7 before #29) | |
| threads | 3: the loop and two helpers (1 before #29) | 17 |
| `RssAnon` after start (`footprint`) | 292 kB (272 kB before #29) | 596 kB |
| allocations of a prepared answer, whole turn of the loop included | 0 | 0 (the worker) |
| server memory per silent connection (`footprint conn`, 10,000 connections) | 97 B, every one being read | 48 B, a queue entry; only 16 are being read |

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
