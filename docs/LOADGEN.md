# The load generator

`loadgen` is the tool this project uses to send requests to the server and to say exactly what
came back. It is a second binary of the same crate (`src/bin/loadgen/`), standard library only,
built by `./scripts/dev.sh build` and copied to `.bin/loadgen`.

This document describes the foundation: request templates, one exchange, the `probe` mode and the
latency histogram. The load modes that send many requests are added by a later task and reuse
all of it.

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
