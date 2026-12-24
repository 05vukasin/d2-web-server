# d2-web-server

![ci](https://github.com/05vukasin/d2-web-server/actions/workflows/ci.yml/badge.svg)

A registration site for a three-race running event ("Maraton 2027"), written from scratch in Rust
as a university networking project. One small executable is the HTTP server, the API, the front end
and the storage. It has **no external Rust dependencies**: HTTP parsing, the epoll event loop, SHA-256,
dates and the on-disk formats are all in `src/`.

The goal beyond the assignment is to serve as many visitors as possible with as little memory,
CPU and bandwidth as possible, and to prove each claim with a measurement. **The measured results
are in [docs/RESULTS.md](docs/RESULTS.md).** See
[docs/BASELINE.md](docs/BASELINE.md) for where it stands, [docs/COST_MODEL.md](docs/COST_MODEL.md) for what one
visitor costs and which resource runs out first, [docs/STATE-PROTOCOL.md](docs/STATE-PROTOCOL.md#measured-what-one-visitor-costs)
for that cost measured in a real browser, before and now, and [docs/PLANNING.md](docs/PLANNING.md)
for where it is going.

All data in this repository is synthetic. This is a school project, not an official registration.

For the oral defence: [docs/ASSIGNMENT.md](docs/ASSIGNMENT.md) maps every requirement of the
assignment to the code and its checks, [docs/WALKTHROUGH.md](docs/WALKTHROUGH.md) explains the code
in reading order, [docs/PROTOCOL.md](docs/PROTOCOL.md) describes what goes over the network, and
[docs/DEFENCE.md](docs/DEFENCE.md) is the demonstration script with likely questions.

## Run it

```
./scripts/dev.sh run          # builds, then serves http://127.0.0.1:7878
./scripts/dev.sh check        # build + unit tests + end-to-end API test + footprint budget
./scripts/dev.sh front cost   # what the page costs in a browser (docs/CLIENT_COST.md)
./scripts/dev.sh counters     # bytes, packets, system calls, memory per request (docs/COUNTERS.md)
./scripts/dev.sh build-small  # optional smallest server, nightly Rust (docs/FOOTPRINT.md)
./scripts/dev.sh build-static # one statically linked file for any x86-64 Linux, .bin/server-static (docs/FOOTPRINT.md)
```

The static build is what `deploy/deploy.sh` ships. It needs the musl target once:
`rustup target add x86_64-unknown-linux-musl`.

Building needs Rust 1.89 or newer (`File::try_lock`, which locks the data folder).

`ADDR` and `DATA` change the listening address and the data folder:
`ADDR=127.0.0.1:8080 DATA=/tmp/try ./scripts/dev.sh run`.

For testing only, `FAKE_NOW=2027-04-15T09:00` (Belgrade local time) starts the server's clock at that
moment; it keeps running from there. The server prints a warning with the shift in seconds, and a
malformed value stops it with exit code 2. This makes the 48-hour rule and the statuses `locked` and
`finished` reachable before the race.

`TRUSTED_PROXY=10.77.0.1` names the one machine allowed to tell the server who the visitor is: from
that TCP peer, and only from it, the `CF-Connecting-IP` header a Cloudflare tunnel writes is taken
as the client's address (when it occurs once and holds one IP address; otherwise the client is the
peer). Unset, the client is always the TCP peer. Set it only when the server is reachable solely
through that proxy, or a visitor connecting from the proxy's address could choose their own.
The server prints which mode is active; a value that is not one IP address stops it with exit
code 2. The address is what the rate limits count by (`src/client.rs`).

Rate limits are on by default ([docs/HTTP.md](docs/HTTP.md), "Rate limits"): per client a bucket
for reads (240, then 20 a second), one for writes (40, then one every 4 s) and one for log-ins and
sign-ups (20, then one every 10 s), and one for the accepted changes of the whole server (210,
then one every 5 s); a refused request gets `429 {"error":"rate_limited"}` with `Retry-After`.
One client (the TCP peer, except the trusted proxy) holds at most 64 open connections per loop;
one more is closed at once ("Open connections per client").
`LIMITS=off` switches them off and prints a warning: use it for benchmarks and for
`test/fill.py`, which otherwise waits out every `429`. The test harnesses set it themselves.

Event loops serve every connection with epoll and hand what may wait (a registration's fsync, a
log-in's password hash) to two helper threads ([docs/EVENT_LOOP.md](docs/EVENT_LOOP.md)). The
thread pool that served them before was removed once the two were compared (#32); a server started
with the old `IO` setting stops with exit code 2 and says that it no longer exists. `LOOPS` is the
number of event loops, each a thread with its own connections, all sharing one listening socket;
the default is one per core the process may use (1 on the one-core reference machine; why, in
docs/EVENT_LOOP.md, "The default number of loops"), and a measurement sets it (`LOOPS=4`); the server
prints `Event loops: <n> (LOOPS)` and runs `LOOPS` + 2 threads. The footprint and counter scripts
use `LOOPS=1` unless it is set, so their numbers do not depend on the machine. `MAX_CONNS` (default
16,384) is the most connections all loops hold at once: the server raises its descriptor limit to
`MAX_CONNS` + 64 + 2 per loop if the hard limit allows, or holds fewer, and prints
`Connections: at most <n> at a time (descriptor limit <m>)`. When every place is taken, a new
connection closes the oldest connection of its loop that has not yet sent a whole request.
Any other value of these stops the server with exit code 2.

SIGTERM or SIGINT (Ctrl+C) stops the event loop in order: it closes the listening socket (new
clients are refused at once) and every connection that has sent nothing, lets the requests under way
finish for at most 2 s, prints `loop <i>: <n> connections` for each loop and
`Shutting down: <n> requests were in flight, <m> finished`, and exits with status 0; a second signal cuts the 2 s short ([docs/EVENT_LOOP.md](docs/EVENT_LOOP.md),
"Shutdown").

Every pull request is checked by GitHub Actions with the same `./scripts/dev.sh check`, plus a
size report in the job summary; no benchmarks run there because shared runners are too noisy.

To try the form, use a person from `data/citizens.csv`, for example `Ana Petrović`,
JMBG `0101990715557`, any valid e-mail address.

```
python3 test/fill.py half     # fill every race to one half through the real API
python3 test/fill.py all      # fill every place
python3 test/fill.py empty    # remove everything (a deployed server: every registration and account)
```

## What it does

- Three races with limited places; the page shows free places and the start list live.
- Registration with name, JMBG (13-digit Serbian personal number), e-mail, race and shirt size.
  The name must match the JMBG in the citizens database; JMBG and e-mail are validated.
- Rules: one registration per day per person, registering closes 48 hours before the start,
  the entry fee applies to runners aged 18 to 70 on race day.
- After registering, the runner gets a text receipt and a QR code for the cash desk.
- A registration can be cancelled from the same device (HttpOnly cookie) or with the code
  printed on the receipt, until 48 hours before the start.
- MOJE PRIJAVE (also `/#moje`) lists a person's registrations by JMBG and e-mail, each with its
  status: in processing, locked in the last 48 hours, or finished.
- User accounts: sign-up with username, password, name, JMBG and e-mail, log-in with username
  and password, then registering by choosing only the race and the shirt size. On the page they
  live under MOJE PRIJAVE: a guest finds ULAZ and NOVI NALOG under the lookup; a logged-in visitor
  sees their registrations there, and the registration form asks only for race and shirt. The page
  cannot read the session cookie, so it keeps only the username in `localStorage` as a hint to ask
  `GET /api/account/me`; a device that never logged in makes no request to `/api/account/`. No two accounts share a username (in any letter case) or a JMBG.
  Passwords are stored only as a salted PBKDF2-HMAC-SHA256 hash (600,000 rounds), accounts are
  in the journal and survive a restart, sessions live in memory and do not. The session cookie
  `s` is `HttpOnly; SameSite=Strict; Path=/api/account`, and the server keeps only its SHA-256.
- VIP places, editing and cancelling for logged-in users:
  every race has 5 VIP places on top of its regular ones, and only a logged-in user can take one
  (`package=vip`); the two pools are counted separately. A logged-in user can change the race and
  the shirt of an own registration under the same rules as a new registration (open race, free
  place in its own pool, one race per day), or cancel it, both until 48 hours before the start.
  A refused edit keeps the old place; a changed race gives a new start number from that race's
  block and frees the old place at once. Package, payment reference and date never change.
  On the page every coin's ring ends with its 5 VIP places, yellow while free, and a VIP runner's
  square in the list has a yellow frame; a guest sees them but cannot take one. A logged-in
  visitor chooses OBIČAN or VIP under the shirt sizes, and under each registration in MOJE PRIJAVE
  finds a row of small pixel icons: QR code, the receipt, and, while it is open, change (the same
  form, for race and shirt) and cancel (press twice, like the list's cross). Picking a race on a day that already holds an open registration of
  the account turns the form into the change of that registration and says why, instead of
  sending a registration the server would refuse with "already registered that day".
- Everything survives a restart: each change is appended to a checksummed journal in one write
  and fdatasynced before the state in memory changes and the client gets its answer.
- One server per data folder: at start the server takes an exclusive lock (`flock`) on the data
  folder, and a second server on the same folder stops with `cannot start: another server is
  already using <dir>` and exit status 1. The kernel drops the lock when the process ends, even on
  `kill -9`, so there is no lock file to clean up. `kill -9` is a supported way to stop the server:
  `test/durability.py` kills it in the middle of a burst of registrations and checks that every
  acknowledged one is still there.

## Layout

| Path | What it is |
|---|---|
| `src/main.rs` | start-up: load data, listen, start the helpers and the event loops |
| `src/event_loop.rs`, [docs/EVENT_LOOP.md](docs/EVENT_LOOP.md) | each of `LOOPS` threads serves its connections with epoll, a state per connection, absolute deadlines; all share one listening socket |
| `src/helpers.rs` | two helper threads for the event loop: registrations, log-ins and every other request that may wait for the disk, a password hash or a lock |
| `src/conns.rs` | connection table: slots with generations, deadline queue |
| `src/http.rs`, `src/request.rs`, [docs/HTTP.md](docs/HTTP.md) | HTTP/1.1 over TCP: a request is parsed without copying within fixed limits, straight from the loop's buffer, and answered with a prepared response or one built for it |
| `src/prepared.rs` | prepared responses: built once per state, published as one set, read by every loop without locking |
| `src/errors.rs` | the fixed error answers (400, 403, 404, 405 with `Allow`, 413, 431, 500, 501, 505): no body, built once, only copied |
| `src/wire.rs`, `docs/STATE-PROTOCOL.md`, `test/state_vectors.txt` | the state line format served at `GET /s`: encoder, its one description, shared test vectors |
| `src/router.rs` | routes and the JSON API |
| `src/assets.rs`, `src/assets/gzip.rs`, `src/assets/deflate.rs`, [docs/PAGE.md](docs/PAGE.md) | the front end, compiled into the binary; the page with the current state inside it, its gzip variant assembled per change from a stored block and the tail compressed at build time |
| `src/csp.rs`, [docs/CSP.md](docs/CSP.md) | the page's content security policy: its one script by SHA-256, nothing loaded, no form posts, no framing; 210 B on the page's 200s, checked in a browser by `./scripts/dev.sh front sync` |
| `src/store.rs` | in-memory state, journal, the rules that need a lock |
| `src/accounts.rs`, `src/sessions.rs`, `src/account_api.rs` | user accounts and password hashing, log-in sessions in memory, the `/api/account/` endpoints |
| `src/citizens.rs` | citizens database: small CSV plus a 3-bytes-per-person binary file |
| `src/journal.rs` | the journal: record format, scanner, opening with repair of an unfinished last record, appending |
| `src/crc32.rs` | CRC-32, the checksum at the end of every journal line |
| [docs/DURABILITY.md](docs/DURABILITY.md), `test/fsync_time.py`, `test/powercut_client.py` | what "an acknowledged registration is never lost" means, the measured cost of a synced write, the failures and their tests, the power-cut procedure |
| `src/model.rs` | races, shirts, a registration |
| `src/receipt.rs` | the text receipt (Serbian) |
| `src/qr.rs` | the QR code for the cash desk: one fixed symbol, encoder and tests |
| `test/qr_lab.py`, `docs/QR.md` | the QR code explained step by step; checks against qrencode, zbar and ZXing, and the mask measurement |
| `src/jmbg.rs`, `src/date.rs`, `src/crypto.rs` | control digit, calendar and Belgrade time, SHA-256 and random tokens |
| `static/` | the front end: a skeleton (`index.html`) plus modules in `css/` and `js/`, joined at build time by `build.rs` into one document, no framework, no web fonts (see `docs/FRONTEND.md`) |
| `src/bin/loadgen/`, `docs/LOADGEN.md` | the load generator, a second binary that shares no code with the server |
| `scripts/bench.py`, `docs/BENCHMARKING.md`, `docs/bench/log.txt` | the benchmark runner: pinned cores, preflight checks, repetitions with their spread, interleaved comparisons, and the log of real sessions |
| `src/bin/floor.rs`, `scripts/profile.py`, `docs/PROFILING.md` | where the CPU time of one request goes: the server next to the kernel-floor reference server, and its memory map (`./scripts/dev.sh profile`) |
| `docs/OS_LIMITS.md` | the operating system's limits under load, how each shows up in a result, and the steps the owner may take |
| `src/alloc_count.rs`, `docs/COUNTERS.md` | test build only: counts heap allocations per request and guards them with budgets |
| `src/sys.rs` | epoll, eventfd, signalfd, accept4 and limits: the only `unsafe` code, behind a safe interface |
| `static/index.html` | the whole front end: one document, no framework, no web fonts |
| `test/e2e.py` | end-to-end test of the API against the real binary |
| `test/conns.py` | the event loop under silent, slow, broken and greedy clients |
| `test/fill.py`, `test/gen_citizens.py` | fill the races; generate the 8-million-citizen test database |
| `docs/COST_MODEL.md`, `scripts/capacity.py`, `scripts/bounds.py` | the cost of one visitor, the capacity it leaves per resource, and the bound for each (inputs in `docs/cost_inputs.tsv`) |
| `scripts/dev.sh` | the only way to build and test (one build at a time, shared target directory) |
| `deploy/`, `docs/DEPLOYMENT.md` | the reference virtual machine (1 vCPU, 1 GB) and how to create, start and stop it |
| `deploy/tunnel.sh`, `deploy/btop.sh`, `docs/PUBLIC-TEST.md` | the short public test through a Cloudflare tunnel, and watching the machine live with `btop` |
| `scripts/footprint.py`, `scripts/footprint.budget`, `docs/FOOTPRINT.md` | footprint report: the executable and the resident memory broken down (`./scripts/dev.sh footprint`), and its limits (`footprint check`) |

## API

| Request | Answer |
|---|---|
| `GET /` | the page with the current state (the body of `GET /s`) in `<script id="s0" type="text/plain">`, so a first visit is one request (docs/PAGE.md); gzip-compressed when `Accept-Encoding` lists `gzip` (the page is compressed once at build time, the state joined in front of it as a stored block), plain otherwise; `Vary: Accept-Encoding`, a weak `ETag` shared by both that changes with the state, and `304`; the 200s carry the `Content-Security-Policy` (docs/CSP.md) |
| `GET /api/state` | races and the public start list; `ETag` and `304` when nothing changed; with `FAKE_NOW` it ends with `"skew":<seconds>`. `taken` counts regular places; `"vip":5` is the number of VIP places per race, and a VIP entry of the list has a fourth element `1` (`[104,"Ana Petrović",0,1]`) |
| `GET /s` | the same public state as short lines of text (`docs/STATE-PROTOCOL.md`): a header `11<version>`, one line of races, then one line per runner (`1010Ana Petrović`: number, code, name); `Cache-Control: max-age=5`. `POST /s` answers `405` |
| `GET /s/<N>` | what changed since version N, in the same format: `204` with no body when nothing did; `200` with header `10<version>` and the `put` / `remove` records of the changes when N is at most 32 changes back and they are shorter than the full state; otherwise the full state of `GET /s`. `404` unless N is 1 to 10 digits. The page takes its first state from the page itself (or asks `GET /s` when the slot is empty) and then asks this, 15 s after a change and up to 300 s apart while nothing changes, never from a hidden tab (`static/js/state.js`, docs/STATE-PROTOCOL.md "When the page asks") |
| `POST /api/register` (`name, jmbg, email, race, shirt`) | `201` with the registration with its payment reference (`ref`) and QR matrix (`qr`: 21 rows as 6 hex digits each), the cancellation code, the receipt and `"v"`, the version of the state this registration made (the page puts it into its copy itself and asks nothing more, docs/STATE-PROTOCOL.md "The visitor's own changes"); sets the cookie; `Cache-Control: no-store`, since it carries the code. `403 not_verified` when name and JMBG do not go together in the citizens database (one answer for an unknown JMBG and a wrong name) |
| `GET /s` | the same public state as short lines of text (`docs/STATE-PROTOCOL.md`): a header `11<version>`, one line of races, then one line per runner (`1010Ana Petrović`: number, code, name); `Cache-Control: max-age=5`. From the moment the last race closes (2027-04-16 08:00, 48 hours before the marathon) the state is final: header `13<version>` and `Cache-Control: max-age=86400`, for `GET /` and `GET /s/<N>` too (docs/STATE-PROTOCOL.md "The final state"). `POST /s` answers `405` |
| `GET /s/<N>` | what changed since version N, in the same format: `204` with no body when nothing did (once the state is final, `200` with the header `12<version>` alone, so the page stops asking); `200` with header `10<version>` and the `put` / `remove` records of the changes when N is at most 32 changes back and they are shorter than the full state; otherwise the full state of `GET /s`. `404` unless N is 1 to 10 digits. The page takes its first state from the page itself (or asks `GET /s` when the slot is empty) and then asks this, 15 s after a change and up to 300 s apart while nothing changes, never from a hidden tab (`static/js/state.js`, docs/STATE-PROTOCOL.md "When the page asks") |
| `POST /api/register` (`name, jmbg, email, race, shirt`) | `201` with the registration with its QR matrix (`qr`: 21 rows as 6 hex digits each), the cancellation code, the receipt and `"v"`, the version of the state this registration made (the page puts it into its copy itself and asks nothing more, docs/STATE-PROTOCOL.md "The visitor's own changes"); sets the cookie |
| `GET /api/mine` | registrations this device holds a cookie for, each with its QR matrix (`qr`: 21 rows as 6 hex digits each) |
| `POST /api/mine/cancel` (`num`, optional `code`) | `200 {"ok":true,"v":<version>}`: cancels a registration; after an edit by an account the code on the receipt works with the new number |
| `GET /api/mine/receipt/<num>` | the receipt as a text file |
| `POST /api/lookup` (`jmbg, email`) | all registrations of one person, `{"num","name","race","shirt","vip","fee","status"}` with status `open`, `locked` or `finished`, without the payment reference (`ref`) and without `qr`; `400 bad_jmbg` / `bad_email` for a malformed field |
| `POST /api/account/register` (`username, password, name, jmbg, email`) | `201 {"account":{"username","name"},"registrations":[...],"v":<version>}` (the registrations the account owns, as `me` lists them) and the session cookie; `400 bad_username` / `bad_password` / `bad_jmbg` / `bad_email`, `403 not_verified`, `409 username_taken` / `jmbg_taken`, `503 accounts_full` |
| `POST /api/account/login` (`username, password`) | `200 {"account":{...},"registrations":[...]}`, the body of `me`, and the session cookie; `403 bad_login` for an unknown user and a wrong password alike |
| `POST /api/account/logout` | always `200 {"ok":true}`; ends the session and deletes the cookie |
| `GET /api/account/me` | `{"account":{...},"registrations":[...]}`: every registration with the account's JMBG and e-mail, with `qr`; `401 no_session` without a valid session |
| `POST /api/account/reg` (`race, shirt`, optional `package`: `regular` or `vip`) | `201 {"registration":{...},"receipt":"...","v":<version>}` with JMBG, name and e-mail from the account and no cancellation code; `401 no_session`, `400 bad_race` / `bad_shirt` / `bad_package`, `409 closed` / `full` (no place in the chosen pool) / `day_taken` |
| `POST /api/account/reg/edit` (`num, race, shirt`) | `200 {"registration":{...},"receipt":"...","v":<version>}`; `401 no_session`, `400 missing_num` / `bad_race` / `bad_shirt`, `404 no_registration` (no such number, or not this account's), `409 edit_closed` (its race is in the last 48 hours), and when the race changes `409 closed` / `full` / `day_taken`. Nothing to change answers `200` without `"v"` and writes nothing |
| `POST /api/account/reg/cancel` (`num`) | `200 {"ok":true,"v":<version>}`; `401 no_session`, `400 missing_num`, `404 no_registration`, `409 cancel_closed` |
| `GET /api/account/receipt/<num>` | the receipt as the file `potvrda-<num>.txt`, without a cancellation code; `401 no_session`, `404 no_registration` |
| `HEAD` of any path | the status line and headers of the `GET` answer, `Content-Length` included, and no body: `HEAD /api/state` with its `ETag` is `304`, `HEAD /api/mine` is `200`, an unknown path `404`, `HEAD /api/register` `405` |
| any `POST` | `403 {"error":"cross_site"}` before anything else when the browser marks it as sent from another site (`Sec-Fetch-Site` present and not `same-origin`); a client without the header, such as `curl`, is let through (docs/HTTP.md, "Requests from other sites") |
| any request | `429 {"error":"rate_limited"}` with `Retry-After` (1, 4 or 10 s by the client's bucket, 5 s for the server-wide limit of changes) and `Cache-Control: no-store` when a rate limit is reached (docs/HTTP.md, "Rate limits"); never with `LIMITS=off` |
| any request above from `POST /api/register` on | `503 {"error":"busy"}` with `Retry-After: 1` when 1,024 such requests already wait for the two helper threads (event loop only, docs/EVENT_LOOP.md) |

Every answer under `/api/account/` carries `Cache-Control: no-store`, except the bodiless `404` and
`405`.

Errors are JSON with a short code, for example `{"error":"day_taken"}`; the front end turns codes
into Serbian text. JSON is sent as `application/json`, without a `charset`. An unknown path (`404`),
a wrong method (`405`, with `Allow: GET, HEAD` or `Allow: POST`) and a request the parser refuses
(`400`, `413`, `431`, `501`, `505`) get a fixed answer with no body (`src/errors.rs`). Response
heads carry no reason phrase and no space after the colon (`HTTP/1.1 304 `, `Connection:close`):
both are optional in RFC 9112, and each is one switch in `src/prepared.rs` ([docs/HTTP.md](docs/HTTP.md)). The user interface is in Serbian; code, comments and documentation are in English.

## Data

`data/citizens.csv` is a small hand-made list and is checked first. `data/citizens.bin` holds
8,104,195 made-up citizens born 1962 to 2008, at 3 bytes per person, in 24.8 MB (24,813,360 bytes).
It is not in git; rebuild it with `python3 test/gen_citizens.py` (needs numpy, about 10 to 25
seconds). Every person is a pure function of their JMBG and a fixed seed, so the file always comes
out identical, with SHA-256 `f9b369d2f79b48888a06fd31b6740f561d31097efb43096723fd077db79d78cf`.
The file carries a format version: a file of another format version stops the server with a
message that says how to rebuild it. A missing `citizens.bin` is fine: only `citizens.csv` is used.
[docs/CITIZENS.md](docs/CITIZENS.md) shows, with `test/citizens_bound.py`, that the data holds
20.1 bits per person, so the 24.5-bit file is 22 % above its information bound.
`data/registrations.log` is the journal: a header line, then one line per registration or
cancellation, each ending with its CRC-32 and carrying a sequence number one higher than the line
before (the format is described at the top of `src/journal.rs`). An unfinished last record, the
trace of a crash in the middle of a write that no client was told about, is cut off at start and
kept in `data/registrations.log.cut`. Damage anywhere else, or a journal in the old format without
checksums, makes the server refuse to start with exit status 3 instead of guessing, and the file is
left untouched for a person to restore or salvage. `DATA=<folder> ./d2-web-server salvage`, typed
once by a person, never listens on a port and refuses to run while a server holds the folder. On a
journal damaged in the middle it keeps every record whose checksum is correct, writes a clean journal
(new id, same version) with the atomic replace described below, keeps the damaged file as
`data/registrations.log.damaged`, and reports the lost lines by line number and byte offset only,
never their contents. On an intact journal it changes nothing.
At every start, and while running as soon as 256 records are no longer needed (cancellations,
edits and the registrations they replaced), the journal is rewritten to its live content: a header
that keeps the version and the next start number of every race, then the accounts and the live
registrations. The new file is written as `data/registrations.log.new`, synced and renamed over the
journal, so after a crash at any point the journal is the old one or the new one, never a mix; a
cancelled person's JMBG and e-mail address leave the file at the next rewrite.

Third-party code: see [THIRD_PARTY.md](THIRD_PARTY.md).
