# Baseline

The measured starting point, taken on the commit that introduced this file. Every optimisation is
judged against these numbers. "Measured" means it was observed on the development laptop
(16 logical cores, 14 GB RAM, Linux 6.18, loopback). "Estimate" means it was reasoned, not counted.

## Size on disk

| What | Value | How |
|---|---|---|
| Server executable (release, with the front end inside) | 819,392 B | measured |
| Rust source | 1,605 lines in 12 files | measured |
| Citizens database, 8,112,577 people | 40.6 MB, exactly 5 bytes per person | measured |
| Journal with 90 registrations | 13,379 B (about 149 B per registration) | measured |

## Memory

| What | Value | How |
|---|---|---|
| Resident memory right after start | 3.0 MB, of which 0.4 MB anonymous (the program's own data) | measured |
| Resident memory after 90 registrations and about 1.1 million requests | 4.1 MB | measured |
| Threads | 17 (main + 16 workers) | measured |

The rest of the resident memory is file-backed: the executable and the C library.

## Bytes on the wire

| Response | Body | Headers | Notes |
|---|---|---|---|
| `GET /` | 35,125 B | 152 B | not compressed today; gzip -9 gives 13,751 B, brotli 11 gives 12,389 B (measured) |
| `GET /` after #68 (comment lines, indentation and empty lines removed at build time) | 33,062 B | | gzip -9 gives 12,942 B, was 13,740 B on the same sources (measured with `./scripts/dev.sh size`) |
| `GET /` after #69, plain (no `Accept-Encoding: gzip`) | 35,456 B | 182 B | the page has grown since #68; the same body as before #69, only the headers changed (`Vary`, weak 8-digit `ETag`, `Cache-Control: max-age=0, s-maxage=1`): 35,638 B in total, was 35,608 B |
| `GET /` after #69, gzip (`Accept-Encoding: gzip`) | 13,486 B | 206 B | compressed once by `build.rs` with `gzip -9 -n` (gzip 1.15): 13,692 B in total, fits the 14,480 B a new TCP connection may send in its first round trip |
| `GET /` after #69, unchanged (`304`) | 0 B | 129 B | repeats `Vary`, `ETag` and `Cache-Control` (RFC 9110 section 15.4.5); was 74 B |
| `GET /` after #64, both 200s | | +210 B | the `Content-Security-Policy` (docs/CSP.md): 407 B of headers on the gzip page (was 197), 384 B on the plain one (was 174); the 304 stays 113 B |
| `GET /qr.js` | 20,387 B | | fetched only when a QR code is first opened; gzip 7,365 B, brotli 6,434 B |
| `GET /api/state`, all 90 places taken | 2,646 B | 158 B | gzip -9 of the body gives 910 B |
| `GET /api/state` unchanged (`304`) | 0 B | 74 B | the whole message is 74 bytes |

A first visit is two requests (`/`, `/api/state`), plus one `/api/mine` the first time a device
ever opens the site. After that the page asks `/api/state` every 15 seconds while the tab is visible.
A browser's request is typically 400 to 600 bytes of headers (estimate), so the request is larger
than the `304` it gets back.

## Throughput and latency (loopback, load generator on the same machine)

These are the numbers of the starting point. Where the project stands now, measured with pinned
cores and repetitions, is in [RESULTS.md](RESULTS.md).

64 client threads, each opening a new connection per request, 5 seconds:

| Request | Requests per second | p50 | p99 |
|---|---|---|---|
| `GET /api/state` unchanged (`304`) | about 117,000 | 0.50 ms | 1.35 ms |
| `GET /api/state` full (`200`, 2.8 KB) | about 113,000 | 0.52 ms | 1.42 ms |

An earlier run of the same test on the same day gave about 70,000 requests per second. Numbers on
this laptop move by tens of percent with whatever else is running, and the load generator competes
with the server for the same cores. Treat them as an order of magnitude until the measurement
topic delivers a repeatable method.

## Known limits of the current design

| Limit | Value | How |
|---|---|---|
| Connections handled at the same moment | 16 (one per worker) | by design |
| 16 connections that send nothing, then one real client | the client waits 2.6 s (until the 3 s read timeout frees a worker) | measured |
| Allocations per request | 34 (`/api/state`, 304), 33 (`/api/state`, 200), 33 (`/`, 200), 34 (`/`, 304), 76 (`POST /api/register` rejected, 400); see `docs/COUNTERS.md` | measured, `./scripts/dev.sh test alloc_ -- --nocapture` |
| System calls per request | 10.0 for `GET /api/state` (304) and for `GET /`: `accept4` 1, `setsockopt` 2, `recvfrom` 1, `sendto` 1, `close` 1, `futex` 4 (handing the connection to a worker and waking it) | measured in CI with `strace -f -c`, `./scripts/dev.sh counters` (`docs/COUNTERS.md`) |
| One lookup in the 8-million-citizen file | 1.3 microseconds: one 2 KB read and a binary search | measured |

## Correctness

`./scripts/dev.sh check`: 13 unit tests and 49 end-to-end checks pass, including 30 simultaneous
registrations for 19 remaining places (exactly 19 succeed) and a restart in the middle.
