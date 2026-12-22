# How a request is read

## The path of one request

Event loops serve every connection with epoll (`src/event_loop.rs`, [EVENT_LOOP.md](EVENT_LOOP.md)),
never waiting for a single client.

1. A loop accepts a connection (`accept4`, which also gives the client's address) and tries to
   read at once: most clients send the request together with the end of the handshake. A peer
   that already holds 64 connections of this loop is closed at once instead ("Open connections
   per client" below).
2. It reads into its one buffer of `REQUEST_BUFFER` = 6,144 bytes, made once when the loop starts,
   and calls `request::parse` on it (`src/request.rs`). Usually the whole request arrives in that
   first read. A request that arrives in pieces is copied into a buffer of its connection and
   parsed again from its start after every piece; the connection waits in epoll meanwhile.
3. The whole request must arrive within 5 s of `accept` (closed between 5 and 6 s,
   `DEADLINE_SECS`); data in pieces does not extend it.
4. `parse` returns a `Request` whose fields are slices of the buffer: nothing is copied, and
   headers the server does not look at are not stored. Or it returns a status to refuse with.
5. A `GET` or `HEAD` for a prepared target (`/`, `/api/state`, `/s`, `/s/<N>` for the current
   version and the recent ones) is answered by
   `http::answer_prepared` with bytes built in advance: it reads only the request and the current
   set of prepared responses, so it never blocks, never allocates and takes no lock. A `HEAD` gets
   the first `head_len` bytes of the `GET` answer: the same status line and headers, including
   `Content-Length`, and no body; a `304` has no body anyway. Everything else goes to
   `http::answer_dynamic` (`src/http.rs`), which may block (a registration waits for `fsync`) and
   may allocate: the handlers in `src/router.rs` and `src/account_api.rs` build the answer in an
   output buffer. The requests that call into the store are handed to one of two helper threads
   (`src/helpers.rs`), which run `answer_dynamic` for them, so the loop never waits. A `HEAD` is
   routed there as a `GET` and the body is cut off, so the handlers never see `HEAD`
   (`HEAD /api/mine` is the `GET` answer without its body, `HEAD /api/register` is `405`, an
   unknown path `404`).
6. Before the answer is chosen, `client::address` decides who the client is, for the rate limits
   (`src/client.rs`): the TCP peer, or, when that peer is exactly `TRUSTED_PROXY`, the address in
   its `CF-Connecting-IP` header, if the header occurs once and holds one IP address. The parser
   keeps that header's first value and counts its lines. Without `TRUSTED_PROXY` this is one
   comparison; in every mode it allocates nothing and makes no system call. Then the rate limits
   (`src/limit.rs`, "Rate limits" below) spend one token of that client's bucket for this kind of
   request; an empty bucket is answered at once with the fixed `429`, before anything else.
7. The loop writes the answer at once; only if the client's buffer is full does it keep the rest
   and wait for "writable", with a new deadline for each write the client accepts.
8. The connection is closed: one request per connection. A client that closes, or runs out of
   time, gets no answer.

Reading a request allocates nothing; the cost of a whole request is below.

## Cost of one request

### Allocations

Counted by the counting allocator of the test build (`src/alloc_count.rs`, `docs/COUNTERS.md`):
`./scripts/dev.sh test alloc_ -- --nocapture`. Each test parses the request bytes with
`request::parse` and answers them with `http::answer_prepared`, or `http::answer_dynamic` when
there is no prepared answer, on the test's own thread and without a socket; it answers twice and
reports the second count. The requests carry the browser headers (request line, `Host` and the
nine lines of `src/bin/loadgen/browser_headers.txt`). Reading and writing the socket allocates
nothing, so these are the allocations of the server for one request.

| Request | Before the hot-path epic (`docs/BASELINE.md`) | After #97 | Now |
|---|---|---|---|
| `GET /api/state`, 304 | 34 | 0 | 0 |
| `GET /api/state`, 200 | 33 | 0 | 0 |
| `HEAD /api/state`, 200 | answered 405, not counted | answered 405, not counted | 0 |
| `GET /`, 200 | 33 | 0 | 0 |
| `GET /`, 304 | 34 | 0 | 0 |
| `GET /s/<current>`, 204 | did not exist | did not exist | 0 |
| `POST /api/register`, rejected (400) | 76 | 42 | 42 |

For reference, the request reader before the epic, counted from its source: a minimal request
(2 headers) 14 allocations, `curl` (4 headers) 18, Chrome (14 headers, 589 B) 41, Chrome through a
CDN (23 headers, 915 B) 60, and one more for a 200. That is 7 fixed, 2 per header, and the
regrowths of the line buffer (2 to 3) and of the header list (1 to 4).

The event loop hands connections to nobody, so nothing else allocates per connection (the thread
pool this program had until #32 allocated one block of 31 slots per 31 connections in the channel
that handed connections to its workers). The loop's unit test
`a_prepared_answer_on_the_loop_allocates_nothing` counts a whole turn (accept, table, read, answer,
write, close) of `GET /api/state` and of `GET /` and finds 0 allocations.

### System calls

Measured with `strace` (`./scripts/dev.sh counters`, docs/COUNTERS.md): the event loop makes 6
per request (`accept4` twice, the second of which ends the batch, `epoll_wait`, `recv`, `send`,
`close`). A prepared answer and a built one are both one `send`. (The thread pool this program had
until #32 made 10: two `setsockopt` for its timeouts and four `futex` for handing the connection to
a worker and waking it, instead of the second `accept4` and the `epoll_wait`.)

## Rate limits

The site will be on the public Internet for a short test. Without limits one script can ask as
fast as the network carries: every registration attempt is a journal write with `fdatasync`,
every log-in half a second of password hashing on one of only two helper threads, and a lookup
tells a guesser whether a JMBG and an e-mail belong together. The limits make one address unable to
keep the others waiting, and cost the honest majority nothing measurable.

### A token bucket

A bucket holds at most `burst` tokens and gains tokens at a fixed rate (`per_ms`) up to that
ceiling. Every request spends one; with none left it is refused. So a client may come in a
**burst** (open the page, fetch the state, register) and is held only to the **rate** over a
longer time, which is how people use a site and not how a script floods it. A bucket is two
numbers, the level and when it was last brought up to date: the tokens that dripped in meanwhile
are computed when the client comes back, so nothing ticks in the background. Levels are kept in
millionths of a token, so one token every 4 s is still a whole number per millisecond (250).

### The buckets

| Bucket | Requests | Burst, then | Refused with | What it protects |
|---|---|---|---|---|
| Read, per client | every request that is not a `POST` (the page, the state, `/api/mine`, a wrong method, an unknown path) | 240, then 20 per second | `429`, `Retry-After: 1` | the loop's time and the bandwidth: one address gets at most 20 answers a second. One browser makes 3 requests when it opens the page and 4 a minute after, so 20/s keeps 300 polling browsers behind one shared address (a school's NAT) alive, and 240 lets 80 of them open the page in the same second |
| Write, per client | every `POST` except the two below | 40, then 1 every 4 s | `429`, `Retry-After: 4` | the disk and the state lock: a classroom of 30 behind one address can register at once (30 of 40) |
| Login, per client | `POST /api/account/login` and `/api/account/register` | 20, then 1 every 10 s | `429`, `Retry-After: 10` | the helpers: each is about half a second of password hashing; once its burst is spent, one address keeps one helper busy at most 5 % of the time |
| Changes, the whole server | every accepted change (registration, cancellation, edit, new account), asked in `App::commit` immediately before the journal write | 210, then 1 every 5 s | `429 {"error":"rate_limited"}`, `Retry-After: 5` | the journal: all 105 places can be taken twice over in one burst, after that at most 17,280 records a day (2.6 MB at 149 B each), however many addresses send them |

A **failed guess** costs 3 more tokens of its own bucket (`limit::PENALTY`, charged by the helper
once the answer is known, `helpers::failed_guess`): a `POST` answered `403` (a name that does not
match the JMBG, a wrong cancellation code, a wrong password) or a lookup that finds nothing. So a
guesser gets 10 wrong answers, then 3.75 a minute: 5,400 a day per address, and the roughly 15,000
candidate JMBGs of one known birthday take days per address instead of seconds. A `409` (`full`,
`day_taken`) is not a guess: honest visitors get it.

### Who the client is

The client is what `src/client.rs` says: the TCP peer, or, when the peer is exactly
`TRUSTED_PROXY` (the tunnel), the address in its `CF-Connecting-IP` header. An IPv4 address is one
client; an IPv6 address counts by its /64, because one subscriber gets a whole /64 and could
otherwise look like billions of clients. A header from anyone but the trusted proxy is ignored, so
inventing one does not buy a fresh bucket. Behind the tunnel without `TRUSTED_PROXY`, every visitor
is the tunnel's address and shares one bucket: the mistake shows at once.

### The refusal

A refused request gets one of three fixed answers built once by `src/errors.rs` (148 B each with
`Retry-After: 4`):

```
HTTP/1.1 429 
Connection:close
Content-Type:application/json
Retry-After:4
Cache-Control:no-store
Content-Length:24

{"error":"rate_limited"}
```

`Retry-After` is the time until one token is back, rounded up to a second. `Cache-Control:
no-store`, because a cache that kept a 429 would hand it to everybody. The body carries the code
the page shows (`rate_limited`). Producing it is cheaper than the request it refuses: the same
`send` as any answer, no formatting, no allocation, no helper, no disk, and for a read no lock.
Refusals are counted, never printed one by one: the loop's report line, at most once a second,
says how many requests and changes the limits refused. The server-wide limit of changes is
refused by the store, after the request's checks, as a built `429` with the same headers.

### Memory stays bounded

Each table has 512 rows of 4 slots, 24 B a slot: 48 KB, however many clients appear. A client's
key, mixed with a salt that is random at every start (so nobody can pick addresses that all land
in one row), picks its row. A new client takes a free slot of its row, else one whose bucket is
full again (forgetting it loses nothing), else the one seen least recently. A forgotten client
comes back with a full bucket. So a flood of distinct addresses never grows memory: it can only
make the table forget, and the table fails open, never refusing an innocent client. There are two
shared tables (Write, Login) of 48 KB, all zeros in `.bss` until touched, and one Read table of
48 KB per event loop, allocated when the loop starts (none with `LIMITS=off`).

### One shared table behind a lock, or one per loop

There are several event loops (one per core). One table for all of them is exact, but every
request of every loop would take its mutex: today the hot path takes no lock at all, and with 16
loops the lock's cache line would move between cores on every request. One table per loop needs
no lock, but the kernel spreads one client's connections over the loops, so a per-loop limit only
bounds the total at `LOOPS` times the limit.

The server does both, by what each bucket protects:

- **Reads** are counted per loop (`Loop::reads` in `src/event_loop.rs`). They are the hot path,
  and their limit protects only the loop's time and bandwidth, so the approximation is harmless:
  one address gets at most `LOOPS` x 20 answers a second. On the guest (1 vCPU, one loop) it is
  exact.
- **Writes, log-ins and changes** are counted in the tables all loops share, behind the one mutex
  `limit::LIMITS`. Their limit protects the disk and the helpers, so it must be exact; and these
  requests go on to a helper that takes the state lock, writes the journal or hashes a password,
  so one more short lock is noise next to them. The lock covers a few integer operations and
  never waits for anything; the state write lock may be held while it is taken (in `commit`),
  never the other way round. Nothing panics under it, and a poisoned lock would be taken over
  (`PoisonError::into_inner`): at worst one bucket a token off.

### What the hot path costs now

A `GET` of the page or the state, with the limits on: **no lock** (the loop's own table),
**0 allocations** (`a_prepared_answer_on_the_loop_allocates_nothing` counts a whole turn with the
read limit switched on, and a refused read too), **no system call** (the clock is read once per
wake-up of the loop, through the vDSO, and the system calls per request stay 6), and **24 B of
state per client** in the loop's table: the key, when it was last seen, and the level. The work
is the client's key, one multiplication to pick the row, at most 4 comparisons, and the refill
arithmetic.

`LIMITS=off` in the environment switches every bucket off and prints `WARNING: rate limits are
off` at start-up. It exists for benchmarks and for `test/fill.py`; the test harnesses
(`scripts/harness.py`, `test/e2e.py`, `test/conns.py`, `test/front.py`) start the server with it,
except the checks of the limits themselves (`section_rate_limits` and `section_connection_cap` in
`test/e2e.py`). It switches the cap on open connections below off too.

### Open connections per client

A bucket counts requests, but a client can cost the server without sending one: it connects and
stays silent. Each such connection holds a place in the loop's table until its deadline, and when
the table is full the eviction rule (docs/EVENT_LOOP.md, "A full table") closes the oldest
connection that has not sent a request, which may be somebody else's. So the loops also count
open connections by client, and one more than the cap is refused.

| | |
|---|---|
| Cap | **64** connections open at once per client and loop (`limit::PER_CLIENT`) |
| Counted by | the TCP peer (`client::key`: an IPv4 address or an IPv6 /64): at accept no byte of the request has arrived, so `CF-Connecting-IP` cannot be read yet |
| Exempt | the trusted proxy (`TRUSTED_PROXY`): behind the tunnel every visitor arrives from its address. Tunnel traffic is bounded by the tunnel instead (a quick tunnel carries at most 200 requests in flight, and its edge forwards only complete requests) |
| Counted at | `enter` in `Loop::admit`, before the connection takes a place; `leave` in `Conns::remove_at`, the one function every close goes through (answered, expired, evicted, failed, shut down) |
| Refused with | an immediate close: the accepted socket is dropped, nothing is sent |
| Off | with `LIMITS=off`, like the buckets |

**Why 64.** A browser opens at most 6 connections to one host, and this server answers one request
per connection and closes, so a browser's connections live for milliseconds. 64 is ten browsers
behind one address opening the page in the same instant, or far more behind a NAT whose requests
come one after another; a client that only holds silent connections gets 64 of the 16,384 places
and would need 256 addresses to fill the table.

**Why a close and not an answer.** At accept time the client has sent nothing, so there is no
request to answer. A fixed `429` would cost a `send` for a client that, if it is the one holding
64 silent connections, does not read answers; and writing before reading the request means that
the request bytes still arriving would make the kernel reset the connection at close anyway. A
close is the cheapest thing that is still correct: the descriptor has to be closed in every case,
HTTP lets a server close a connection that has not received a request, and a browser that sees it
retries. The refusals are counted on the report line, never printed one by one.

**One count per loop, no lock.** Like the read buckets, each loop has its own count
(`limit::Gate`, kept in its connection table), so the accept path takes no lock: with several
loops a client can hold `LOOPS` x 64 at most; on the guest (one loop) the cap is exact. A shared
count would put a lock, or an atomic per client, on every accepted connection, which is every
request.

**What it costs on the accept path.** Every request pays it once: **no lock**, **0 allocations**
(`a_prepared_answer_on_the_loop_allocates_nothing` runs with the gate on; the gate is one 16 KB
box made when the loop starts, none with `LIMITS=off`), **no system call** (still 6 per request),
and the work is the client's key, one multiplication to pick the row, at most 4 comparisons and an
increment; at close one decrement at the seat stored in the connection, no search.

**Memory stays bounded.** 256 rows of 4 seats, 16 B a seat (the key and the count of open
connections): 16 KB per loop, however many addresses connect. A seat is free again as soon as its
client's last connection closes, so nothing needs forgetting. A newcomer whose row is full of
other clients that hold connections is admitted without being counted: the gate fails open, as
the buckets do, and the table's own limit (`MAX_CONNS`) still holds.
`a_flood_of_addresses_never_grows_the_gate` counts it: 100,000 distinct addresses that never close
are all admitted, exactly 1,024 of them are counted, and the gate stays 16,392 B.

## Requests from other sites

A page on another site can make a visitor's browser send a form `POST` to `/api/register`,
`/api/lookup` or any other of our `POST` targets: a form body needs no preflight, so the browser
sends it without asking us. The page cannot read the answer, but the request leaves from the
visitor's address with the visitor's cookies. A busy foreign page could so spread guesses over
thousands of addresses, and the limits per address would not see them; with a logged-in visitor it
could act for the account.

Browsers say where a request comes from in `Sec-Fetch-Site` (Fetch Metadata), a header that the
browser writes itself and that no page script can set or change. `request::parse` keeps it like
`CF-Connecting-IP`, as one more arm of its table of header names (the first value counts), and
`router::route` checks it before anything else (`router::cross_site`):

| `Sec-Fetch-Site` | A `POST` is | Why |
|---|---|---|
| `same-origin` | answered | our own page; every `fetch` of `static/js/` sends this |
| `same-site` | refused | another host under the same registrable domain is still somebody else's page (behind a shared tunnel domain, another tunnel can be one) |
| `cross-site` | refused | another site |
| `none` | refused | a request the visitor started outside any page (typed, a bookmark); a `POST` never comes that way in normal use |
| missing | answered | `curl`, scripts, and browsers older than Chrome 76 (2019), Firefox 90 (2021) and Safari 16.4 (2023) never send it |

The refusal is the fixed `403 {"error":"cross_site"}` of `src/errors.rs`: built once, no
allocation, answered before any field is read, any lock is taken or any password is hashed. Being
a `403` to a `POST`, it costs the sender's bucket a failed guess (`helpers::failed_guess`), like
any wrong answer. A `GET` is never refused: no `GET` changes anything, and the cookies a `GET`
reads (`p<num>` of `/api/mine`) are `SameSite=Strict` already.

**Why a missing header is let through.** The header protects against one thing only: a browser
used by another site. A browser that does that today sends the header, so the refusal catches it.
A client without it is either a program (which can send whatever it likes and was never stopped
by a header) or a browser old enough that refusing it would lock out an honest visitor. What such a
client can do is bounded by the limits per address below.

## What a guesser can still do

The limits above are the only defence against guessing; nothing else is added for it. These are
the rates they allow, derived from `limit::WRITE` (40, then 1 every 4 s), `limit::LOGIN` (20, then
1 every 10 s) and `limit::PENALTY` (a failed guess costs 4 tokens), per address (an IPv4 address,
or an IPv6 /64):

| What is guessed | Through | Wrong answers per address | So |
|---|---|---|---|
| a JMBG for a known name (one answer, `403 not_verified`, for an unknown JMBG and a wrong name) | `POST /api/register` | 10 at once, then 3.75 a minute: 5,400 a day | the roughly 15,000 candidates of one known birthday take 2.8 days, 1.4 on average for a hit; a hit is a real registration in that person's name, written to the journal and shown in the public list |
| the same | `POST /api/account/register` | 5 at once, then 1.5 a minute: 2,160 a day | 6.9 days for the 15,000; the identity check comes before the password hash, so these cost no hash |
| whether a JMBG exists, without the name | either of the two | none any more | both failures are the same bytes (e2e "a wrong name and an unknown JMBG get the same answer, byte for byte") |
| the e-mail of a known JMBG, or the JMBG of a known e-mail | `POST /api/lookup` (an empty list is a failed guess) | 5,400 a day | the answer shows number, race, shirt and status, never the payment reference or the QR code |
| a cancellation code (128 random bits) | `POST /api/mine/cancel` | 5,400 a day | 2^128 / 5,400 days: never |
| a password | `POST /api/account/login` | 5 at once, then 1.5 a minute: 2,160 a day | for every user name together, from that address |

What remains, in numbers:

- **More addresses multiply the rates.** An attacker with A addresses gets A times the table. An
  IPv6 subscriber with a /56 (common for home connections) holds 256 /64s: 1,382,400 register
  guesses a day, the 15,000 candidates in about 16 minutes. A foreign page can no longer lend its
  visitors' addresses (above), except those of browsers without the header.
- **The connection cap does not change these rates.** One request per connection: the cap (64
  per client and loop) bounds how many connections one address holds at once, not how many
  requests it sends; the buckets bound those.
- **Successes are bounded for the whole server.** However many addresses, accepted changes stop at
  210 at once, then 1 every 5 s (`limit::CHANGES`): a crowd of addresses that registers wins at
  most that, and while it does, honest visitors get `429` too.
- **Timing.** An unknown JMBG is answered before the typed name is compared, a wrong name after:
  a difference of well under a microsecond (estimate: a lower-casing and a comparison of about 20
  bytes) under network jitter of milliseconds, at a few attempts a minute. It is not removed.
- **Log-in hashes cost time.** Each log-in, failed or not, is about half a second of password
  hashing, and one hash runs at a time (`App::hash_gate`); at 1 every 10 s per address that is 5 %
  of it, so about 20 addresses keep it busy. Log-ins and sign-ups then wait, and while both
  helpers wait for it, the other requests that need a helper wait in the queue behind them; the
  page and the state, answered by the loops, do not. This is the limit of #61, not new.

## Limits

| Limit | Value | Reasoning |
|---|---|---|
| Request head (request line, headers, empty line) | 4,096 B in total (`MAX_HEAD`) | A Chrome poll is 589 B; through a CDN with its extra headers 915 B; a page navigation through a CDN 1,114 B. Ten of our cookies add 398 B, CDN cookies up to about 650 B. 4,096 B is twice the largest realistic head and one memory page. |
| Number of headers | none | Headers are not stored; 4,096 B bounds the work. |
| Body | 2,048 B (`MAX_BODY`) | The largest legitimate form (61 non-ASCII name characters, a 254-character e-mail address, URL-encoded) is 664 B; a typical one is 80 B. |
| Time to receive the whole request, and each step of a write | 5 s, closed between 5 and 6 s (`DEADLINE_SECS`) | Every legitimate request fits in one TCP segment, so 5 s cover lost segments and their retransmission. The loop's clock ticks in whole seconds; partial data does not extend the request's deadline, so a client that sends one byte every few seconds is dropped, not kept for ever; each write the client accepts gives 5 s more. |

## Statuses for a refused request

| Status | When |
|---|---|
| 400 | malformed: a method that is not upper-case letters, a target that does not start with `/`, a missing version, a header without a colon or with a space before it, a folded header line, a second `Content-Length`, a CR inside a line |
| 413 | `Content-Length` over 2,048 |
| 431 | no end of the head within 4,096 bytes |
| 501 | any `Transfer-Encoding` (chunked bodies are not supported) |
| 505 | an `HTTP/` version other than 1.0 and 1.1 |
| 429 | the client's bucket for this kind of request is empty ("Rate limits" above); unlike the others it has a body, `{"error":"rate_limited"}` |

These answers have no body: they are the fixed answers of `src/errors.rs` (below), sent as they
are without touching the output buffer. Of several `Cookie` headers only the first counts
(browsers send one). When the server refuses a request before the client has finished sending it
(413, 431), the unread bytes make the kernel reset the connection on close; the answer has already
been sent. The event loop
avoids that: after the fixed answer it shuts down its sending side and reads and discards until the
client closes or the deadline passes (`Draining`, docs/EVENT_LOOP.md).

## The response head

Every response is written by three functions in `src/prepared.rs` (`begin`, `header`, `end`), the
only code that formats a response; the fixed error answers of `src/errors.rs` are built by them
too, once per process. The head is as short as RFC 9112 allows, set by two switches at the top of
`src/prepared.rs`:

- **No reason phrase** (`REASON_PHRASE = false`): the status line is `HTTP/1.1 304 ` and CRLF.
  RFC 9112 section 4 makes the phrase optional and tells clients to ignore it; HTTP/2 has none.
  The space after the code stays: the grammar requires it. `true` sends `OK`, `Not Found`, ... again.
- **No space after the colon** (`COLON = b":"`): `Connection:close`. RFC 9112 section 5 allows
  optional white space there, and none is the shortest. `b": "` puts the space back.

Every header the server sends, and why:

| Header | Verdict | Reference and decision |
|---|---|---|
| Status line reason phrase (`OK`, `Not Modified`) | removed | RFC 9112 section 4: optional, clients ignore it. 2 to 31 bytes per response. |
| `Connection: close` | required | RFC 9112 section 9.6: a server without persistent connections MUST send it. |
| `Content-Length` | required with a body | Without it the body would end at the close and a cut-off transfer could not be detected. Left out on 304 and 204 (RFC 9110 section 8.6); `0` on the bodiless errors. |
| `Content-Type` | required with a body, never without | RFC 9110 section 8.3. The writer leaves it out when the body is empty. |
| `charset` on `application/json` | removed | RFC 8259 section 11 defines no charset parameter; JSON is UTF-8. Kept on `text/html` and `text/plain`. |
| `ETag` | useful; required on 304 | RFC 9110 section 15.4.5. The page and `/api/state`. |
| `Cache-Control` | useful | The page, the state, `no-store` on personal answers. A 304 repeats the 200's (RFC 9110 section 15.4.5). |
| `Vary` | required with the gzip page | The page has two codings; a cache must keep them apart. |
| `Content-Encoding` | required on the gzip page | RFC 9110 section 8.4. |
| `Set-Cookie`, `Content-Disposition` | required for the feature | Registration and session cookies; the receipt download. |
| `Content-Security-Policy` | the two page 200s only | The second line of defence behind `esc()` (#64, docs/CSP.md): 210 B; not on the 304, which keeps the stored copy's headers (RFC 9111 section 4.3.4). |
| `X-Content-Type-Options: nosniff` | the receipts only | Text a visitor typed, sent as a file (#64, docs/CSP.md); 32 B. |
| `Allow` | required on 405 | RFC 9110 section 15.5.6: `GET, HEAD` for `/`, `/api/state`, `/s`, `/api/mine`, `/api/account/me`; `POST` for the forms. |
| `Date` | not sent | The owner's decision (#100): it would add 37 B to every response, and nothing here needs it: the page takes the time from the state's own fields and caches use `max-age`. RFC 9110 says an origin server with a clock should send it, so this is a known deviation. |
| `Server` | not sent | Says nothing a client needs. |

### Sizes (measured with the server of #99)

| Answer | Before #99 | After |
|---|---:|---:|
| "nothing new" as the JSON 304 of `/api/state` (16-digit ETag) | 74 B | 60 B |
| "nothing new" as the 204 of `GET /s/<current>` | 72 B | 60 B |
| the page, gzip, 200: head only | 206 B | 197 B (407 B with the policy of #64) |
| the page, 304 | 129 B | 113 B |
| 404 | 116 B | 53 B |
| 405 (`Allow: GET, HEAD` / `Allow: POST`) | 134 B | 70 B / 65 B |
| a refused request (400 from the parser) | 120 B | 53 B |
| a rejected registration (`{"error":"bad_jmbg"}`, 400) | 134 B | 105 B |

### The fixed error answers

`src/errors.rs`: 400, 403, 404, 413, 431, 500, 501, 505 and two 405s (with `Allow: GET, HEAD` and
with `Allow: POST`), each `Connection: close`, `Content-Length: 0` and no body, and the three 429s
of the rate limits (with a JSON body, above), built once and then only copied: answering a wrong request takes no formatting and no allocation. The JSON refusals of
the API (`{"error":"full"}` and the others, `router::fail`) stay JSON: the page reads their codes.

## Known deviations from RFC 9110 and 9112

- No `Date` header (#100).
- A request without `Host` is accepted (RFC 9112 section 3.2 asks for 400): the server has one site.
- No persistent connections, by design (docs/PLANNING.md, target design point 1).
- Request bodies with `Transfer-Encoding` are refused with 501.
- A bare LF is accepted as a line end (RFC 9112 section 2.2 permits it).
