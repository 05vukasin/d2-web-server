# How a request is read

## The path of one request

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
7. The connection is closed: one request per connection. A client that closes, or runs out of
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

Outside the worker one allocation remains per 31 connections: the unbounded `std::sync::mpsc`
channel that hands connections to the workers (`src/pool.rs`) allocates a block of 31 slots at a
time. It goes away with the event loop.

### System calls

Counted from the code (`strace` is not installed on the development laptop; the CI numbers of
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

## Statuses for a refused request

| Status | When |
|---|---|
| 400 | malformed: a method that is not upper-case letters, a target that does not start with `/`, a missing version, a header without a colon or with a space before it, a folded header line, a second `Content-Length`, a CR inside a line |
| 413 | `Content-Length` over 2,048 |
| 431 | no end of the head within 4,096 bytes |
| 501 | any `Transfer-Encoding` (chunked bodies are not supported) |
| 505 | an `HTTP/` version other than 1.0 and 1.1 |

The body of these answers is `bad request`. Of several `Cookie` headers only the first counts
(browsers send one). When the server refuses a request before the client has finished sending it
(413, 431), the unread bytes make the kernel reset the connection on close; the answer has already
been sent.
