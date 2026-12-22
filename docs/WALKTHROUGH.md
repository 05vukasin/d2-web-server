# Walkthrough: the code in reading order

This document answers "explain this file" and "what happens when I click this". It names files
and functions, never line numbers: search for `fn <name>`. The full file list is the Layout table
of the [README](../README.md); the wire format is in [PROTOCOL.md](PROTOCOL.md).

## 1. The two parts

| Part | Where | What it is |
|---|---|---|
| Server | `src/`, one Cargo package with no external dependencies | an HTTP server, the API, the rules and the storage |
| Client | `static/` (`index.html`, `css/*.css`, `js/*.js`), joined by `build.rs` | one HTML page with plain JavaScript, no framework ([FRONTEND.md](FRONTEND.md)) |

`build.rs` runs before the compiler, joins the `static/` modules into one document and gzips it;
`src/assets.rs` embeds the result (`INDEX`) in the executable, so the server sends the page without
reading the disk. The page and the server share no code: the page only sends HTTP requests to the
API. There is no console client.

The files that the assignment's rules live in:

| File | Role |
|---|---|
| `src/main.rs` | start-up: environment, citizens and journal, listening socket, the accept loop |
| `src/pool.rs` | 16 worker threads and the channel that hands them connections; the panic policy |
| `src/http.rs`, `src/request.rs` | one request in, one response out, within fixed limits ([HTTP.md](HTTP.md)) |
| `src/router.rs`, `src/account_api.rs` | method and path to a handler; guests' endpoints and `/api/account/...` |
| `src/store.rs` | `App`: the state in memory, every rule that needs a lock, the path of every change |
| `src/model.rs` | races, shirts, a registration; capacity, 48 hours, fee, status |
| `src/journal.rs`, `src/crc32.rs` | the file `registrations.log`: format, append, replay, repair, rewrite |
| `src/citizens.rs`, `src/jmbg.rs` | the citizens database; the JMBG's date and control digit |
| `src/date.rs` | calendar and Belgrade time without libraries; `FAKE_NOW` |
| `src/accounts.rs`, `src/sessions.rs`, `src/crypto.rs` | accounts and password hashes, sessions, SHA-256, HMAC, PBKDF2, random bytes |
| `src/receipt.rs`, `src/qr.rs` | the text receipt (Serbian) and the QR code for the cash desk ([QR.md](QR.md)) |
| `src/prepared.rs`, `src/assets.rs`, `src/wire.rs` | answers built once per state: the page, `/api/state`, `/s` ([STATE-PROTOCOL.md](STATE-PROTOCOL.md)) |

`src/conns.rs`, `src/limit.rs` and `src/sys.rs` prepare an event loop and a rate limiter of later
topics; `conns` and `limit` are not used while serving yet (`sys` only raises the listen backlog).

## 2. The life of one registration

The visitor has filled in the form and pressed POTVRDI.

**In the page.** The submit handler in `static/js/register.js` marks fields that are clearly wrong
(`jmbg` recomputes the control digit, `MAIL` checks the e-mail's shape) and stops if any is marked.
Otherwise `post` (in `static/js/state.js`) sends `fetch('/api/register', {method:'POST', body: new
URLSearchParams(...)})`. The browser opens a TCP connection (three-way handshake), sends the
request and waits.

**Accepting.** `main` (`src/main.rs`) has bound a `TcpListener` to `ADDR` and raised its backlog to
4,096 (`sys::set_backlog`). Its loop calls `listener.accept()`, which returns the connected
`TcpStream` and the client's address, and passes both to `ThreadPool::execute` (`src/pool.rs`),
which puts them into an `mpsc` channel. If `accept` fails (usually no free file descriptor), `main`
prints the error and sleeps 50 ms.

**A worker takes it.** Each of the 16 threads loops on `receiver.lock().unwrap().recv()`; the
first free one gets the connection and calls `serve_guarded(&app, || worker.serve(stream, peer))`.
`serve_guarded` catches a panic (section 4).

**Reading.** `Worker::serve` (`src/http.rs`) sets a 3 s write timeout, then loops: `request::parse`
on the bytes so far (`Incomplete`, `Complete(req)` or `Invalid(status)`); if incomplete, a read
timeout of whatever is left of `REQUEST_DEADLINE` (3 s) and one `stream.read` into the worker's
6,144-byte buffer. A read of 0 bytes means the client closed; a timeout closes quietly.
`request::parse` never copies: the `Request`'s fields are slices of that buffer.

**Choosing the answer.** `answer_prepared` answers only `GET`/`HEAD` of `/`, `/api/state` and `/s`
from bytes built in advance. A `POST` goes to `answer_dynamic`, which calls `router::route`
(`src/router.rs`): `(Post, "/api/register")` → `register`.

**The handler.** `router::register` reads the fields with `Request::form_value` (URL-decoded),
refuses an unknown race (`Race::from_km`) or shirt (`Shirt::parse`), and calls `App::register`
(`src/store.rs`):

1. Without any lock: `jmbg::birth_date` (13 digits, control digit, real date) → `bad_jmbg`;
   `valid_email` → `bad_email`; `App::check_citizen` → `Citizens::lookup` → `unknown_citizen` or
   `name_mismatch`; `Race::is_open` → `closed`; then two random secrets from `/dev/urandom`
   (`crypto::random_hex`): the cancellation token (only its SHA-256 is kept) and the payment
   reference.
2. `App::add` takes the **write lock** of the state and, while holding it: the pool must have a
   free place (`State::taken` against `Race::places`) → `full`; no registration of this JMBG on the
   same day (`Race::day`) → `day_taken`; the start number is `State::next_number`.
3. `App::commit`: `App::log` → `Journal::append` (`src/journal.rs`) turns the event into one line
   (`encode_event`, ending with a CRC-32), writes it with one `write_all` and waits for
   `sync_data` (`fdatasync`): the line is on the disk. Only then `State::apply` adds the
   registration in memory, `Published::publish` swaps in the new prepared answers (`prepare`), and
   `compact_if_needed` may rewrite the journal. The lock is released when `add` returns.

If the disk write fails, nothing changed in memory and the client gets `500 storage`.

**The answer.** Back in `router::register`: `registration_json` (with the QR matrix from
`qr::code`), the cancellation code and `receipt::text` go into one JSON object, status `201`, and a
`Set-Cookie: p<num>=<token>; HttpOnly; SameSite=Strict; Path=/api/mine`. `http::build` writes the
status line, `Connection: close`, the headers, `Content-Length` and the body into the worker's
output buffer (`prepared::begin`, `header`, `end`), and `send` writes it with one `write_all`.

**Closing.** `serve` returns; the `TcpStream` goes out of scope and its destructor closes the socket:
the server sends the first `FIN`. One request, one connection.

**Back in the page.** The handler shows the start number, whether the fee is paid, and the link
POTVRDA .TXT, a `data:` URL holding the receipt text, so saving it needs no second request. Then
`ask` asks `GET /s/<version>`, which now answers with the one new line, applies it and redraws the
coins and the list.

## 3. Why one request per connection

The comment on `Worker::serve` gives the reason: the page loads once and afterwards asks "anything
new?" every 10 s to 5 minutes. A kept-alive connection would hold a worker doing nothing between two questions;
with 16 workers, 16 idle visitors would block everyone else. Closing after each answer keeps every
worker free for the next client. The price is a TCP handshake and close per request (about ten
packets around a 60-byte "nothing new" answer, 74 bytes when [CAPTURE.md](CAPTURE.md) was recorded). The server says so in
every answer with `Connection: close`.

## 4. Threads and locks

```
 main thread                       16 worker threads (src/pool.rs)
 accept() --(TcpStream, addr)--> [ mpsc channel, receiver behind a Mutex ] --> Worker::serve
                                                                                   |
   App (src/store.rs), shared through Arc:                                         v
   citizens      read-only, no lock                         <-- every request reads/changes
   state         RwLock<State>: registrations, counters, accounts
   journal       Mutex<Journal>: only taken while the state write lock is held
   published     Mutex<Arc<Set>> + generation counter: the prepared answers
   sessions      Mutex<HashMap>: token hash -> (account, expiry)
   hash_gate     Mutex<()>: at most one password hash at a time, never with the state lock
```

- **Many readers, one writer.** `GET /api/mine`, the lookup and `me` take the read lock; every
  change takes the write lock, so the check "is there a free place?" and the write that takes it
  are one step. That is why 30 people racing for 19 places get exactly 19 `201` and 11 `full`.
- **The hot path takes no lock.** `answer_prepared` reads the worker's own `Arc<Set>`; a worker
  takes the `published` mutex only when the generation counter says the set changed
  (`Reader::current`).
- **A panic.** `serve_guarded` catches it. If no lock was poisoned, only that connection is lost.
  If a lock of `App` is poisoned (`App::poisoned`), the data behind it may be half changed, so the
  server calls `abort()`; a restart replays the journal, which holds every acknowledged change.

## 5. The rules and where each is enforced

| Rule | Function | Code |
|---|---|---|
| race and shirt known | `Race::from_km`, `Shirt::parse`, `account_api::package` | `bad_race`, `bad_shirt`, `bad_package` |
| JMBG format and control digit | `jmbg::birth_date`, `jmbg::control_digit` | `bad_jmbg` |
| e-mail format | `store::valid_email` | `bad_email` |
| name belongs to the JMBG | `App::check_citizen` | `unknown_citizen`, `name_mismatch` |
| open until 48 h before the start | `Race::is_open` | `closed`, `edit_closed`, `cancel_closed` |
| places (regular and VIP pools) | `App::add`, `App::edit` with `State::taken`, `Race::places` | `full` |
| one registration per day | `App::add`, `App::edit` | `day_taken` |
| fee from age on race day | `Registration::pays_fee`, `jmbg::age_on` | `"fee":true/false` |
| status | `Registration::status` | `open`, `locked`, `finished` |
| unique username and JMBG of accounts | `State::can_add_account` | `username_taken`, `jmbg_taken` |
| only own registrations | `Account::owns`, `State::owned` | `no_registration` |

## 6. The journal and start-up

`DATA/registrations.log` is text, one record per line, each ending with its CRC-32: `H` header,
`R` registration, `C` cancellation, `E` edit, `A` account (fields in [PROTOCOL.md](PROTOCOL.md) and
at the top of `src/journal.rs`). Every record carries a sequence number one higher than the one
before, so a lost or repeated line is noticed.

At start `App::open`: `Citizens::open` loads `citizens.csv` (and `citizens.bin` if present);
`Journal::open` locks the data folder (a second server on it stops with "another server is
already using"), cuts off an unfinished last line left by a crash (kept in
`registrations.log.cut`), refuses damage elsewhere (exit status 3), and returns the records;
each goes through `State::apply`, the same function live requests use, so the state after a
restart is exactly the state before. Then the journal is rewritten to its live content when it
holds dead records. Details: the README's Data section and `test/durability.py`.

## 7. Time

All times are Unix seconds (UTC). `date::local_to_unix` turns the races' Belgrade times into
seconds, with `date::offset`: +2 h from the last Sunday of March to the last Sunday of October
(01:00 UTC), +1 h otherwise. "48 hours before" is `start - 48 * 3600` seconds, so it is 48 real
hours even across a change of clocks (in 2027 summer time starts on 28 March, before the window).
`FAKE_NOW=2027-04-15T09:00` makes `main` call `date::set_shift`; `date::now` adds that shift to
the real clock, and the public state carries it as `skew` so the page uses the same clock.

## 8. Identity

`citizens.csv` holds `jmbg,first_name,last_name`, 120 made-up people. `jmbg::birth_date` reads
`DDMMYYYRRBBBK`: date, region, serial and the control digit
`K = 11 - (7(a+g) + 6(b+h) + 5(c+i) + 4(d+j) + 3(e+k) + 2(f+l)) mod 11`, where 10 and 11 become 0
(`jmbg::control_digit`); `YYY` of 900 or more is 1900s, below it 2000s. The name check compares
lower-cased names with single spaces, so `ana  PETROVIĆ` matches.

## 9. Passwords

A password is never stored (`src/accounts.rs`). Sign-up draws a 16-byte random **salt** and stores
`PBKDF2-HMAC-SHA256(password, salt, 600,000 rounds)` (`accounts::hash_password`,
`crypto::pbkdf2_sha256`). HMAC-SHA256 is SHA-256 keyed with the password; PBKDF2 chains it 600,000
times (`PBKDF2_ROUNDS`), so every guess of someone who stole the journal costs that much work. The
salt makes the same password hash differently in two accounts, so one precomputed table cannot
crack them all. Log-in recomputes and compares in constant time (`crypto::same`). An unknown user
is hashed against a dummy account, so both failures cost the same time and answer `bad_login`.
Cost of one log-in: about 0.47 s (measured: three `curl` log-ins on the development laptop took
0.467 to 0.472 s; an indication, not a benchmark). `hash_gate` lets one hash run at a time.

## 10. Sessions and cookies

Log-in makes a random 32-hex-digit token; the server keeps only its SHA-256 with the account and
an expiry of 7 days (`src/sessions.rs`, at most 4 sessions per account). The browser gets
`Set-Cookie: s=<token>; HttpOnly; SameSite=Strict; Path=/api/account; Max-Age=604800`:

- `HttpOnly`: page scripts cannot read it, so injected JavaScript cannot steal it;
- `SameSite=Strict`: the browser does not send it with a request another site starts (no
  cross-site request forgery);
- `Path=/api/account`: it travels only to the account endpoints, not with the page or the state;
- `Secure` is added when a proxy says the visitor came over HTTPS (`X-Forwarded-Proto: https`).

Logging out deletes the session on the server (`Sessions::end`) and the cookie (`Max-Age=0`).
Guests' cookies `p<num>` work the same way with `Path=/api/mine`. Every `/api/account/...` answer
has `Cache-Control: no-store`.

## 11. What the page does and what it never decides

The page draws, checks the obvious, and asks. It never decides a rule: free places, the 48 hours,
the citizens database, the fee and the status always come from the server, and every refusal is a
code that `static/js/text.js` (`ERR`) turns into Serbian text. Its own checks (JMBG digit, e-mail
shape, a race with no free place drawn as unusable) only save a round trip. It cannot read the
session cookie; it keeps only the username in `localStorage` as a hint to ask `GET /api/account/me`.
`ask` asks `GET /s/<version>`, less often the longer nothing changes, never from a hidden tab
(`plan` and `wake`); an unchanged state is a `204` with no body (docs/STATE-PROTOCOL.md).

## 12. The console client

There is none. The owner decided that the web page is the only client (the assignment allows a
console interface but does not require it).
