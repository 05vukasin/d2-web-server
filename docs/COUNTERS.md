# Counters

Deterministic numbers about the server: the same code and the same request always give the same
result, however busy the laptop is. Unlike requests per second, implementers may measure and
report these themselves (rule 4 of `CLAUDE.md`).

## Allocations per request

### How it works

In the test build only (`#[cfg(test)]`), the program's global allocator is `Counting`
(`src/alloc_count.rs`): the system allocator with two counters in front, the number of calls and
the number of bytes requested. The counters are thread-local, so a test measures only what its own
thread did, even while the test harness runs other tests on other threads at the same time. The
release binary does not contain this code and is byte for byte the same as without it.

Each test serves one request through the real `http::serve` and `router::route` over a real
loopback socket. The test thread itself serves the connection (the handler borrows the `App`), which
is what makes a per-thread count correct.

### What is counted

- Every call to `alloc`, `alloc_zeroed` and `realloc` made by the thread that serves the connection,
  from just before `http::serve` is called until it returns, and the sum of the requested sizes
  (for `realloc`, the new size). A `realloc` counts as one allocation: growing a `Vec` or a
  `String` is a visit to the allocator too.

### What is not counted

- Frees.
- The client thread of the test, `accept`, and starting the client thread.
- Handing the connection to the thread pool. In the real server the pool's channel allocates a
  block roughly once per 31 messages; this cost is known and outside the window.
- One-time costs: the first use of some standard-library facilities (and the page's ETag, computed
  once per process) allocates once per process or per thread. Each test therefore serves the same
  request twice and reports the second measurement, so the numbers do not depend on test order.

### How to run it

```
./scripts/dev.sh test alloc_ -- --nocapture
```

prints one line per request. The requests carry the `browser` header profile of the load generator
(`src/bin/loadgen/browser_headers.txt`), so the counts reflect what a browser sends.

### Current numbers

| Test | Request | Status | Allocations | Bytes |
|---|---|---|---|---|
| `alloc_state_304` | `GET /api/state` with the current ETag | 304 | 34 | 10509 |
| `alloc_state_200` | `GET /api/state` | 200 | 33 | 10753 |
| `alloc_page_200` | `GET /` | 200 | 33 | 45607 |
| `alloc_page_304` | `GET /` with the current ETag | 304 | 34 | 10505 |
| `alloc_register_rejected` | `POST /api/register` with a wrong JMBG control digit | 400 | 76 | 10666 |

### Budgets

Each test fails when its count exceeds a budget constant at the top of the test module in
`src/alloc_count.rs`; the budgets equal the numbers above. So an allocation added on a hot path is
a failing test.

- A pull request that removes allocations lowers the budget in the same change.
- Raising a budget needs a sentence in the pull request saying what was bought with it.
