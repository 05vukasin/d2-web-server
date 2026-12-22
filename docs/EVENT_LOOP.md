# The event loop

`src/event_loop.rs` serves every connection from one thread. It is the default; `IO=threads`
selects the earlier pool of 16 workers (`src/pool.rs`), kept until a measured comparison decides
which of the two stays (#32).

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
accept -> Reading --request complete--> answer -> write --all sent--> close
            |   \                                     \--would block--> Writing --all sent--> close
            |    \--request invalid--> fixed error answer, shut down our side -> Draining -> close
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
- **Handling** exists in `src/conns.rs` for #29, which moves blocking work to helper threads.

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

## What still blocks the loop

Nothing on the loop may wait except `epoll_wait`, with these exceptions, which #29 moves to helper
threads. While one of them runs, every other client waits:

| Request | Work on the loop thread |
|---|---|
| a registration (`POST /api/register`, and the account ones that change the journal) | with `citizens.bin`, two `pread` of the citizens file; then one `write` and one `fdatasync` of the journal; every 256 dead records, a rewrite of the journal (create, write, `fsync`, rename, `fsync` of the folder) |
| a log-in or a new account | one PBKDF2-HMAC-SHA256 with 600,000 rounds; a new account also the journal `write` and `fdatasync` |

Problems are counted, not printed per connection (a terminal write can block): one line on standard
error at most once per second says how many accepts failed, connections were refused and handlers
panicked.

## Panics

A panic while one connection is handled is caught around that connection, as in
`pool::serve_guarded`: it gets the fixed 500 if nothing was sent to it yet and is closed. If the
panic left a lock of the shared state poisoned, the server stops (`abort`) and a restart replays the
journal. Without the catch, a panic would end the only thread, which is the whole server.

## The constants

| Constant | Value | Where |
|---|---|---|
| `DEADLINE_SECS` | 5 | `src/event_loop.rs` |
| `ACCEPT_BATCH` | 64 | `src/event_loop.rs` |
| `TOKEN_LISTENER` | `u64::MAX` (#29 adds `MAX - 1` for its waker, #30 `MAX - 2` for signals) | `src/event_loop.rs` |
| `REQUEST_BUFFER` | 6,144 B | `src/request.rs` |
| `MAX_CONNS` | 16,384 (environment variable) | `src/main.rs` |
| spare descriptors | 64 | `src/main.rs` |

## Numbers (deterministic, measured for #28)

| | Event loop | `IO=threads` |
|---|---|---|
| system calls per request (`./scripts/dev.sh counters`) | 6.0 | 10.0 |
| threads | 1 | 17 |
| `RssAnon` after start | 276 kB | 596 kB |
| allocations of a prepared answer, whole turn of the loop included | 0 | 0 (the worker) |
| server memory per silent connection (`footprint conn`, 10,000 connections) | 97 B, every one being read | 48 B, a queue entry; only 16 are being read |
