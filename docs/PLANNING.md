# Planning

How the roadmap is produced, what it is aiming at, and how it is split.

The work goes in two phases:

1. **Planning.** One planner per topic studies the code, decides on a design and writes it down
   as GitHub issues detailed enough to be implemented without further questions.
2. **Implementation.** Each task issue is picked up by one implementer, in its own git worktree,
   and delivered as one pull request that the maintainer reviews and merges.

This document is the shared brief for both. Read `CLAUDE.md` and `docs/BASELINE.md` as well.

## What we are optimising for

In this order:

1. **The assignment is complete and defensible.** Every requirement works, and the owner can
   explain every line. A change that makes the code harder to explain needs a strong reason.
2. **Many visitors on a small machine.** The reference machine is a virtual machine with 1 vCPU
   and 1 GB of RAM. Count what one visitor costs in bytes, requests, CPU time and memory, and
   lower it.
3. **Every claim is measured.** State the number before, the number after, and how it was taken.
   Say "estimate" when it is one. Where a theoretical bound exists (entropy, bandwidth, the
   congestion window), compute it and show how close we are.

## The shape of the problem

These facts drive every design decision:

- There are at most 90 places (105 with the VIP places still to be added). The state changes a
  few hundred times in the lifetime of the site, counting cancellations.
- It is read millions of times. Almost every request can be answered with bytes that were
  prepared earlier.
- Once every place is taken or registration has closed, the public state never changes again.
- Visitors only look; a small fraction registers. Registration can afford a disk read and an
  fsync, reading the page cannot afford anything.

## Target design

Decisions already taken. Plans must fit them; if you believe one is wrong, say so in your epic
under "Disagreements" with numbers, and plan for the decision as written anyway.

1. **HTTP/1.1, one request per connection, `Connection: close`.** No keep-alive, no WebSocket, no
   long polling. An idle visitor holds no socket and no memory on the server. (Measured: with
   keep-alive and 16 workers a 17th visitor waited 4.9 s; without it, 0.4 ms.)
2. **The state has a version.** A counter that grows by one with every accepted change
   (registration, cancellation, later edits). Everything derived from the state is rebuilt when
   the version changes, never per request.
3. **Prepared responses.** A hot response is a complete byte string, status line and headers
   included, built once per version and shared by all threads. Serving it means choosing the
   right buffer and writing it. No formatting and no allocation on the hot path.
4. **The first visit is one request.** The page arrives with the current state inside it.
5. **Afterwards a visitor asks "anything new since version N?"** and gets either a minimal
   "no" or only the changes since N. A visitor who is not looking at the tab asks nothing, and
   once the state can no longer change nobody asks at all.
6. **Caches may answer for us.** URLs, validators and freshness headers are chosen so that the
   browser cache and a CDN in front of the server can serve repeat requests correctly without
   reaching the origin.
7. **Zero external Rust crates**, as in `CLAUDE.md`. Build-time helpers must not make
   `cargo build` depend on tools that a plain Rust installation lacks, unless the plan gives a
   fallback.
8. **Personal data stays on the server.** The public state holds start number, name and race.
9. **The front end stays one HTML document** in the current pixel-art style, in Serbian, without
   a framework or web fonts.

## Topics

Each topic has one planner. The key is used as the label `area:<key>`.

| Key | Scope |
|---|---|
| `homework` | Gap analysis against the assignment and the features still missing: the "my registrations" view by JMBG and e-mail with statuses, accounts (register and log in), VIP places, changing a registration, cancelling when logged in, the requirement that client and server are two separate projects, and the documentation needed for the defence. |
| `measurement` | A load generator inside this repository, a repeatable benchmark method, operating-system limits that distort results, CPU and memory profiling, continuous integration, and the framework for proving how close we are to a theoretical limit. |
| `page-delivery` | Everything about `GET /`: build pipeline, minification, compression, embedding the current state so the first visit is one request, fitting the response in the first TCP round trip, browser caching and an offline-capable repeat visit. |
| `state-protocol` | Versioned state, the "anything new since N?" request, sending only changes, a compact wire format shared by Rust and JavaScript, cache headers for a CDN, and when the front end asks at all. |
| `http-core` | `src/http.rs` and request dispatch: prepared responses, parsing without copying, limits, the allocation-free hot path, lean response headers. |
| `event-loop` | Replacing the thread pool with a readiness-based loop (epoll through hand-written FFI), per-core scaling, timeouts for silent connections, listen backlog, graceful shutdown, and io_uring as a later step. |
| `footprint` | Memory and executable size: static linking, compiler profile, thread stacks, memory per connection, and an honest list of what is not worth shrinking. |
| `citizens-db` | The citizens database: encoding closer to the entropy bound, the option of deriving it from a seed, lookups without allocation, a versioned file format. |
| `durability` | The journal: torn writes, checksums, compaction, atomic replacement, what fsync does and does not guarantee, recovery tests, shutdown. |
| `abuse-protection` | A security review of the whole service, rate limiting, connection limits, security headers, cookie and request-forgery review, handling of personal data at rest. |
| `front-rendering` | What the page costs on the visitor's device: number of DOM nodes, animation cost, the background scene, layout on phones, accessibility, script size. |
| `qr-server-side` | Replacing the third-party QR library with an encoder written for this project, the payload format, and the cash-desk side of scanning it. |
| `deployment` | Running on the reference virtual machine: creating it, deploying, a metrics endpoint, dashboards, exposing it through a tunnel with a CDN cache, and a safe plan for an online load test. |
| `pixel-art` | Animated pixel scenes in the owner's palette-animation format: shrinking the format, loading after first paint, the player, and the asset pipeline. Lowest priority. |

Topics overlap at the edges. Stay inside your scope. Where your plan needs something from another
topic, write the assumption down under "Interfaces" in your epic, using the other topic's key, and
do not design its internals.

## What a planner delivers

Planning is read-only: do not change files in the repository and do not run `cargo`. You may read
everything, run small experiments that only read (for example `gzip -9c file | wc -c`, a Python
snippet, the prebuilt `./.bin/server` on your own port with a temporary `DATA` folder), and search
the web for specifications. Cite what you rely on.

1. **One epic issue** for the topic, labelled `epic` and `area:<key>`, titled
   `[<key>] Epic: <outcome>`, containing:
   - the outcome in two or three sentences, and the numbers it should move, from and to;
   - the design in enough depth that a reader understands every task that follows;
   - the ordered list of task issues as a checklist, with dependencies;
   - **Interfaces**: what you assume from other topics, and what you offer them;
   - **Rejected alternatives**, each with the reason;
   - **Disagreements** with the target design, if any;
   - **Open questions for the owner**, only for choices that are truly theirs.
2. **Task issues**, labelled `task`, `area:<key>`, one priority (`P1` must, `P2` should, `P3` nice)
   and one size (`size:S` under about 100 changed lines, `size:M` under 400, `size:L` more, to be
   avoided), titled `[<key>] <imperative sentence>`. Aim for four to nine per topic. One task is
   one pull request, and it must leave the project working.

Decide. Do not leave "option A or B" for the implementer. A task that needs the owner's choice
gets the label `needs-decision` and says exactly what the choice is and what you recommend.

### Task issue template

```
## Why
The problem, with numbers from docs/BASELINE.md or your own measurement.

## What
The behaviour after the change, stated so it can be checked: formats byte by byte, endpoints,
status codes, limits, exact text.

## How
The implementation plan, step by step: files and functions to add or change, data structures,
algorithms, and code sketches for anything non-obvious. Name the traps.

## Files
To change, to add, and files that must not be touched.

## Acceptance criteria
- [ ] A checklist of verifiable statements, with commands and expected output or numbers.
- [ ] New or changed checks in test/e2e.py and unit tests, listed by name.
- [ ] ./scripts/dev.sh check passes.

## Out of scope
What this task deliberately leaves alone, and which issue or topic covers it.

## Depends on / conflicts with
Issue numbers inside your topic; topic keys outside it.

## Notes for the defence
Two or three sentences the owner can use to explain this change and why it was made.
```

Write for an implementer who has only the issue, the repository and `CLAUDE.md`. They have not
read this conversation or the other issues.

## Roadmap order

The maintainer merges the epics into one roadmap issue after planning. The intended order:

1. `homework`, because the assignment comes first.
2. `measurement`, so that everything after it can be judged.
3. `page-delivery`, `state-protocol`, `qr-server-side`: fewer bytes and fewer requests.
4. `http-core`, then `event-loop`, with `footprint` alongside: more visitors per machine.
5. `durability`, `abuse-protection`, `citizens-db`: correctness under stress, and the data.
6. `front-rendering`, `pixel-art`: the visitor's device.
7. `deployment`: the reference machine, monitoring, and the public test.
