# How a request is read

## The path of one request

By default one thread serves every connection with epoll (`src/event_loop.rs`,
[EVENT_LOOP.md](EVENT_LOOP.md)): it accepts, reads into its one buffer of `REQUEST_BUFFER` = 6,144
bytes, parses with the same `request::parse`, answers with the same `answer_prepared` and
`answer_dynamic` and closes, never waiting for a single client; the requests that call into the
store go to two helper threads, which run `answer_dynamic` for them. A request that arrives in pieces is
copied into a buffer of its connection; the deadline of the whole request is 5 s (closed between 5
and 6 s). With `IO=threads` the steps below, the thread pool, serve instead; both paths stay until
one of them is deleted after the comparison (#32).

1. `main` accepts a connection with `listener.accept()`, which also gives the client's address,
   and hands `(TcpStream, SocketAddr)` to the thread pool (`src/main.rs`, `src/pool.rs`).
2. A free worker calls `Worker::serve(stream, peer)` (`src/http.rs`). The worker owns one request
   buffer of `REQUEST_BUFFER` = 6,144 bytes and one output buffer, both made once when it starts.
3. It reads into the buffer, after whatever arrived before, and calls `request::parse` on all of
   it (`src/request.rs`). While the answer is `Incomplete` it reads again. Usually the whole request
   arrives in the first read.
4. Each read may wait only for what is left of the 3-second deadline of the whole request.
5. `parse` returns a `Request` whose fields are slices of the buffer: nothing is copied, and
   headers the server does not look at are not stored. Or it returns a status to refuse with.
6. A `GET` or `HEAD` for a prepared target (`/`, `/api/state`, `/s`, `/s/<N>` for the current
   version and the recent ones) is answered by
   `http::answer_prepared` with bytes built in advance: it reads only the request and the current
   set of prepared responses, so it never blocks, never allocates and takes no lock. A `HEAD` gets
   the first `head_len` bytes of the `GET` answer: the same status line and headers, including
   `Content-Length`, and no body; a `304` has no body anyway. Everything else goes to
   `http::answer_dynamic`, which may block (a registration waits for `fsync`) and may allocate: the
   handlers in `src/router.rs` and `src/account_api.rs` build the answer in the output buffer and
   it is sent with one `write_all`. A `HEAD` is routed there as a `GET` and the body is cut off, so
   the handlers never see `HEAD` (`HEAD /api/mine` is the `GET` answer without its body,
   `HEAD /api/register` is `405`, an unknown path `404`).
7. Before the answer is chosen, `client::address` decides who the client is, for the rate limits
   (`src/client.rs`): the TCP peer, or, when that peer is exactly `TRUSTED_PROXY`, the address in
   its `CF-Connecting-IP` header, if the header occurs once and holds one IP address. The parser
   keeps that header's first value and counts its lines. Without `TRUSTED_PROXY` this is one
   comparison; in every mode it allocates nothing and makes no system call.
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
nothing, so these are the allocations of the worker for one request.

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

Outside the worker one allocation remains per 31 connections with `IO=threads`: the unbounded
`std::sync::mpsc` channel that hands connections to the workers (`src/pool.rs`) allocates a block of
31 slots at a time. The event loop has no channel; its unit test
`a_prepared_answer_on_the_loop_allocates_nothing` counts a whole turn (accept, table, read, answer,
write, close) of `GET /api/state` and of `GET /` and finds 0 allocations.

### System calls

Measured with `strace` (`./scripts/dev.sh counters`, docs/COUNTERS.md) for #28: the event loop
makes 6 per request (`accept4` twice, `epoll_wait`, `recv`, `send`, `close`), the thread pool 10
(below, plus 4 `futex`). Before `strace` was installed they were counted from the code (`strace` is not installed on the development laptop; the CI numbers of
`docs/COUNTERS.md` measure it): `accept4` in the acceptor; then in the worker `setsockopt` twice
(write and read timeout), one `recv`, one `send`, `close`. That is 6 per request, plus one to three
`futex` calls for handing the connection to a worker and waking it. Unchanged by this step: a
prepared answer and a built one are both one `send`.

## Limits

| Limit | Value | Reasoning |
|---|---|---|
| Request head (request line, headers, empty line) | 4,096 B in total (`MAX_HEAD`) | A Chrome poll is 589 B; through a CDN with its extra headers 915 B; a page navigation through a CDN 1,114 B. Ten of our cookies add 398 B, CDN cookies up to about 650 B. 4,096 B is twice the largest realistic head and one memory page. |
| Number of headers | none | Headers are not stored; 4,096 B bounds the work. |
| Body | 2,048 B (`MAX_BODY`) | The largest legitimate form (61 non-ASCII name characters, a 254-character e-mail address, URL-encoded) is 664 B; a typical one is 80 B. |
| Time to receive the whole request | 3 s in total (`REQUEST_DEADLINE`) | Every legitimate request fits in one TCP segment. 3 s covers one lost segment and a second loss on a fast path. A client that sends one byte every few seconds is dropped after 3 s, not kept for ever. |
| Write | 3 s without progress (`WRITE_STALL`) | |
| Event loop (default): whole request, and each step of a write | 5 s, closed between 5 and 6 s (`DEADLINE_SECS`) | The loop's clock ticks in whole seconds; partial data does not extend the request's deadline, each write the client accepts gives 5 s more. The two rows above are `IO=threads`. |

## Statuses for a refused request

| Status | When |
|---|---|
| 400 | malformed: a method that is not upper-case letters, a target that does not start with `/`, a missing version, a header without a colon or with a space before it, a folded header line, a second `Content-Length`, a CR inside a line |
| 413 | `Content-Length` over 2,048 |
| 431 | no end of the head within 4,096 bytes |
| 501 | any `Transfer-Encoding` (chunked bodies are not supported) |
| 505 | an `HTTP/` version other than 1.0 and 1.1 |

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
| `Allow` | required on 405 | RFC 9110 section 15.5.6: `GET, HEAD` for `/`, `/api/state`, `/s`, `/api/mine`, `/api/account/me`; `POST` for the forms. |
| `Date` | not sent | The owner's decision (#100): it would add 37 B to every response, and nothing here needs it: the page takes the time from the state's own fields and caches use `max-age`. RFC 9110 says an origin server with a clock should send it, so this is a known deviation. |
| `Server` | not sent | Says nothing a client needs. |

### Sizes (measured with the server of #99)

| Answer | Before #99 | After |
|---|---:|---:|
| "nothing new" as the JSON 304 of `/api/state` (16-digit ETag) | 74 B | 60 B |
| "nothing new" as the 204 of `GET /s/<current>` | 72 B | 60 B |
| the page, gzip, 200: head only | 206 B | 197 B |
| the page, 304 | 129 B | 113 B |
| 404 | 116 B | 53 B |
| 405 (`Allow: GET, HEAD` / `Allow: POST`) | 134 B | 70 B / 65 B |
| a refused request (400 from the parser) | 120 B | 53 B |
| a rejected registration (`{"error":"bad_jmbg"}`, 400) | 134 B | 105 B |

### The fixed error answers

`src/errors.rs`: 400, 403, 404, 413, 431, 500, 501, 505 and two 405s (with `Allow: GET, HEAD` and
with `Allow: POST`), each `Connection: close`, `Content-Length: 0` and no body, built once and then
only copied: answering a wrong request takes no formatting and no allocation. The JSON refusals of
the API (`{"error":"full"}` and the others, `router::fail`) stay JSON: the page reads their codes.

## Known deviations from RFC 9110 and 9112

- No `Date` header (#100).
- A request without `Host` is accepted (RFC 9112 section 3.2 asks for 400): the server has one site.
- No persistent connections, by design (docs/PLANNING.md, target design point 1).
- Request bodies with `Transfer-Encoding` are refused with 501.
- A bare LF is accepted as a line end (RFC 9112 section 2.2 permits it).
