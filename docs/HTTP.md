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
6. `router::route` answers a `GET` for a prepared target (`/`, `/api/state`, `/s`) with bytes built
   in advance; everything else is built for this request by the handlers in `src/router.rs` and
   `src/account_api.rs`, written into the output buffer and sent with one `write_all`.
7. The connection is closed: one request per connection. A client that closes, or runs out of
   time, gets no answer.

Reading a request allocates nothing. A `GET /api/state` with the browser headers of the allocation
test (`src/alloc_count.rs`: request line, `Host` and the nine lines of
`src/bin/loadgen/browser_headers.txt`) makes 0 allocations in the worker (`docs/COUNTERS.md`).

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
