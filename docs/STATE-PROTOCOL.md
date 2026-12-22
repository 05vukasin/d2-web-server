# The state line format (format 1)

This is the one description of how the server sends the public state: the races and the start
list. The encoder is `src/wire.rs`; the reference decoder is `decode_state` in `test/e2e.py`;
both are checked against the same test vectors, `test/state_vectors.txt`.

`GET /s` answers the whole state in this format, and `GET /s/<N>` what changed since version N
(below). `GET /api/state` (JSON) stays as it is, as the readable view and as the oracle the
end-to-end test compares `/s` with; the page no longer asks it (#39, "The page's decoder" below).

## In one sentence

One runner per line: start number, a one-digit code and the name. Everything else the page needs
(race names, colours, texts) is already in the page, so it is not sent again.

## Grammar

Text in UTF-8. Every line, the last one included, ends with one line feed (LF, byte 0x0A).

```
message = header LF [config LF] *(record LF)
header  = "1" flags version
config  = race *(" " race) [" t" skew]
race    = capacity "," start "," offset "," vip
record  = put / remove
put     = NNN code name
remove  = "-" NNN
```

| Part | Meaning |
|---|---|
| `1` | the format number. A page that finds anything else as the first character is too old and must reload. |
| `flags` | one digit, the sum of the flags below |
| `version` | decimal, the version of the state after this message: the journal's sequence number (`Journal::seq`), which grows by one with every accepted change |
| `capacity` | regular places of the race |
| `start` | the start in Unix seconds (UTC) |
| `offset` | Belgrade's distance from UTC at the start, in minutes (120 in summer), so the page shows local time without a time-zone database |
| `vip` | VIP places of the race (5), on top of the regular ones |
| `t` skew | only with the test clock (`FAKE_NOW`): seconds the page adds to its own clock. It starts with a letter, so it is never read as a race. Absent on the real clock. |
| `NNN` | the start number, three digits with leading zeros |
| `code` | one digit, see below |
| `name` | the runner's name, to the end of the line |

The position of a race in the config line is its race code: 0 = 21 km, 1 = 10 km, 2 = 42 km.

### Flags

| Value | Name | Meaning |
|---|---|---|
| 1 | RESET | forget your copy: a config line follows and the records are the whole list |
| 2 | FINAL | the state will not change any more; stop asking. Set on every answer from the moment the last race closes ("The final state" below) |

`GET /s` always sends RESET, so its header is `11<version>`, and `13<version>` once the state is
final.

### Codes

| Bits | Meaning |
|---|---|
| 0 and 1 | the race: 0 = 21 km, 1 = 10 km, 2 = 42 km |
| 2 | a VIP place |

So 0, 1 and 2 are regular places and 4, 5 and 6 are VIP places; 3 and 7 are unused.

### Records

- `put` adds the entry with that start number at the end of the list, or replaces the entry with
  that number where it is. Applying it twice gives the same list.
- `remove` deletes the entry with that start number, if there is one. Also idempotent.

A full state contains only `put` records, in the order of the server's list. Lists of changes
(`GET /s/<N>`) use both: a registration is a `put`, a cancellation a `remove`.

**An edit is a `remove` and a `put`.** An edit that changes the race also changes the start number
(every race has its own block of numbers), so it is sent as `-<old>` followed by a `put` of the new
number, and a decoder adds that entry at the end of its list. The server's list does the same: an
edit to another number moves the registration to the end (`State::apply_edit`). So the order a
decoder builds from changes is always the order of the server's list, with no record type for
edits. An edit of the shirt only keeps the number and changes nothing public: no record.

"Nothing new" has no body at all (a 204, below), until the state is final: then it is the header
`12<version>` alone.

## Rules that keep the format safe and extensible

- **Names cannot break the framing.** The encoder writes every byte below 0x20 (tab, line feed,
  any control character) as a space. All bytes of a multi-byte UTF-8 letter are 0x80 or above,
  so "ć" passes unchanged. `<` and `&` are sent as they are. The page embeds the state in its HTML
  unescaped (#71, docs/PAGE.md), so a state with a `<` is not embedded and the page asks `GET /s`.
- **Start numbers stay at or below 999.** They are 101 to 399 today. Three digits are then always
  enough, and the name starts at a fixed position (the fifth byte), so a decoder needs no
  separator.
- **New race fields go at the end.** A decoder ignores fields of a race it does not know. That is
  how `vip` was added as the fourth field: a decoder that reads three still works.
- **A new config token starts with a letter**, like `t`. A decoder skips tokens it does not know.
- **A new flag is a new bit** of the flags digit. Three bits fit in one digit (0 to 7).
- **An incompatible change takes a new format number** as the first character of the header.

## An example

Empty server, 64 bytes of body:

```
110
30,1807945200,120,5 40,1807977600,120,5 20,1808028000,120,5
```

After the first three registrations of `test/e2e.py`, 113 bytes:

```
113
30,1807945200,120,5 40,1807977600,120,5 20,1808028000,120,5
1010Ana Petrović
3012Ana Petrović
1020Petar Simić
```

Read the fourth line as: start number 301, code 2 (42 km, regular place), name "Ana Petrović".
A VIP runner of the 10 km race would be `2315Vesna Kostić` (code 5 = 1 + 4).

`Content-Length` counts bytes, not characters: "Ana Petrović" is 12 characters and 13 bytes.

## The answer to GET /s, byte by byte

```
HTTP/1.1 200 \r\nConnection:close\r\nCache-Control:max-age=5\r\nContent-Length:64\r\n\r\n
110\n30,1807945200,120,5 40,1807977600,120,5 20,1808028000,120,5\n
```

| Part | Why |
|---|---|
| status line | required. The reason phrase is optional (RFC 9112 section 4) and not sent; the space after the code is required and stays. |
| `Connection: close` | the server closes every connection after one answer, and RFC 9112 section 9.6 says it MUST then say so |
| `Cache-Control: max-age=5` | a cache (a CDN or the browser) may answer for 5 seconds; this also merges the questions of several tabs of one browser. An answer up to 5 s old is safe: the next one brings the change. |
| `Content-Length` | tells a complete answer from a cut one |
| no `Content-Type` | RFC 9110 section 8.3 is a SHOULD. The page reads the body as text, and it always starts with `1`, so no browser sniffs it as HTML. |
| no `ETag` | the version is in the URL of the questions (`/s/<N>`), so a validator would only add bytes to every question |
| no `Date` | RFC 9110 section 6.6.1 says an origin with a clock MUST send it. We knowingly do not: a Date would change every second, and the answer is built once per version of the state. Caches use the time they received it. |

No header has a space after the colon, which RFC 9112 section 5 makes optional. Both the space and
the reason phrase are decided for all answers together, by two switches in `src/prepared.rs`
(#99, docs/HTTP.md); the end-to-end test keeps the head size in one named constant,
`S_HEAD_BYTES`, so a change of style touches one line there.

Sizes today, read off a raw socket (head + body, plain; the body after `gzip -9` in brackets).
"90 places" is every regular place taken, from the journal `scripts/harness.py` builds:

| State | `GET /s` | `GET /api/state` |
|---|---|---|
| empty | 79 + 64 = 143 B (body gzip 61) | 135 + 275 = 410 B (body gzip 151) |
| 90 places | 81 + 1,879 = 1,960 B (body gzip 806) | 136 + 2,631 = 2,767 B (body gzip 929) |

Before #99 (reason phrase, a space after every colon, `charset` on the JSON) the heads were 84
and 86 B for `/s`, 157 and 158 B for `/api/state`.

## GET /s/N: what changed since version N

A page that holds the state of version N asks `GET /s/<N>` every few seconds. Almost always
nothing has changed, so that answer is the one to make short. N is 1 to 10 ASCII digits; V is the
current version.

| Request | Answer |
|---|---|
| N = V | `204`, no body: nothing new. Once final: `200`, body `12<V>` (FINAL, keep your copy) |
| N < V, at most 32 changes back, and the changes shorter than the full state | `200`, body: header `10<V>` (no flags: keep your copy) and the records of changes N+1 to V in order |
| anything else: N > V, N more than 32 back, changes not shorter, a value above `u32::MAX`, leading zeros | the same bytes as `GET /s`: the full state (RESET) |
| `/s/`, `/s/abc`, `/s/-1`, eleven or more digits, anything after the digits | `404`, like any unknown path |

A change that touched nothing public (a new account, an edit of the shirt only) still counts as a
version: the answer for it is the header alone, `10<V>\n`.

Examples from `test/e2e.py`. Version 2 to 3, Petar registers (21 bytes; "ć" is two):

```
103\n1020Petar Simić\n
```

Two cancellations, from version 3: `105\n-101\n-102\n`.

### How it is answered

Every answer is prepared in advance, in the same `prepare` (`src/store.rs`) that builds `/s`:
`/s/<V>` (the 204) and `/s/<V-1>`, `/s/<V-2>`, ... as long as the list of changes is shorter than
the full state, at most 32 of them. They are answered before the router, like every prepared
target, without allocating (`alloc_state_since_current` in `src/alloc_count.rs` counts 0). The
store keeps the public records of the last 32 changes (`State.recent`, one entry per journal
record, empty for a change with nothing public). A well-formed N with no entry is answered by the
router with the prepared `/s` (`router::state_since`), which checks the digits byte by byte.

The version is the journal's sequence number, so it survives a restart. The recent records are
rebuilt from the journal when the server starts, but only from the records after the journal's
last rewrite; a rewrite (at start, whenever the journal holds a cancellation or an edit) keeps the live registrations, not their
history. A page further back than that simply gets the full state.

### The answers byte by byte

Nothing new, 60 bytes:

```
HTTP/1.1 204 \r\nConnection:close\r\nCache-Control:max-age=5\r\n\r\n
```

One change, 79 + 21 = 100 bytes:

```
HTTP/1.1 200 \r\nConnection:close\r\nCache-Control:max-age=5\r\nContent-Length:21\r\n\r\n
103\n1020Petar Simić\n
```

| Part | Why |
|---|---|
| `204` | "no content" is exactly "nothing new", and a 204 needs no `Content-Length` (RFC 9110 section 8.6 forbids it). No reason phrase, as on every answer (#99). |
| `Connection: close` | as for `GET /s`: the server closes after one answer and must say so |
| `Cache-Control: max-age=5` | the version is in the URL, so one URL has the same right answer for everybody and any cache may give it. An old "nothing new" delays news by at most 5 s; an old list of changes brings the page to an older version, from which it simply asks again. |
| no `ETag` | the version in the URL is the validator; a second one would only add bytes to every question and to every request (`If-None-Match`) |
| no `Content-Type`, no `Date` | as for `GET /s` |

Sizes, read off a raw socket (head + body). The JSON question they replace is
`GET /api/state` with a 35-byte `If-None-Match` header in every request:

| Question | Line format | JSON (`/api/state`) |
|---|---|---|
| nothing new | 60 + 0 = 60 B (no validator in the request) | 60 B (the 304), + 35 B in the request |
| one change (a registration) | 79 + 21 = 100 B | the whole state again: 2,767 B at 90 places |
| too far back | the full state: 1,960 B at 90 places, 143 B empty | 2,767 B / 410 B |

Before #99 "nothing new" was 72 B (the 204) and 74 B (the 304).

Memory, counted by `changes_memory_at_full_state` in `src/store.rs` (not measured as RSS): at
full state with the longest records (90 places, names of 22 bytes, the last 32 changes all
registrations) the 33 prepared answers are 17,205 B of response bytes, their targets and slots in
the sorted list of the set 5,445 B, and the 32 recent records 1,632 B: 24,282 B in all. They are
rebuilt with every change, a few hundred times in the life of the site.

## The final state

Registration for each race closes 48 hours before its start. From the moment the last race has
closed nothing public on the site can change any more, so the server says so once, every cache
may keep the answers for a day, and the pages stop asking for good.

### When the state is final

Every rule of `src/store.rs` that changes the public list asks the same question of the race,
`Race::is_open(now)`, which is `now < Race::closes()`, `start - 48 h`:

| Rule | Refused with | Asks `is_open` of |
|---|---|---|
| registering (`register`, `register_for_account`) | `closed` | the race |
| cancelling with the code (`cancel`) or through the account (`cancel_for_account`) | `cancel_closed` | the registration's race |
| editing (`edit`) | `edit_closed`; `closed` for the target race | the registration's race, and the target race when it changes |

So all three close for a race at one moment, and a race that has closed never changes again: no
registration, no cancellation, no edit into it or out of it. The state is final at
`model::final_at()`, the latest `Race::closes()`: the marathon's, **2027-04-16 08:00 in Belgrade,
06:00 UTC, Unix 1807855200**. One second before it the marathon still takes all three
(`final_at_is_when_the_last_rule_closes` in `src/store.rs`); at it no race takes any.

"All places taken" is not final: a cancellation frees a place until 48 hours before the start.
The page only slows down then (`CAP`, "When the page asks").

A new account (and logging in) changes nothing public and stays possible; it still makes a
version, and every answer of that version is final too.

### Who notices the moment

The state becomes final because the clock passes a line, not because a request arrives. Loop 0
of the event loop sleeps at most until that moment (docs/EVENT_LOOP.md, "Deadlines") and then
calls `App::close_if_due(now)`, which takes the state write lock, reads the flag `finished` again,
and republishes the prepared set of the same version with FINAL: once, whatever the number of
loops. `answer_prepared` reads no clock and calls nothing in the store; it serves whatever set is
published.

Two traps are closed under the same lock:

- **A change checked before the moment and written after it.** The rules read the clock before
  they take the lock. `commit` therefore refuses every public change (with the code of its own
  rule) when the clock has reached `final_at` or the final set is already out, so nothing can
  change after a FINAL was sent.
- **A clock that steps back.** Once `finished` is set it is never cleared: a later change (a new
  account) is published final again, and public changes stay refused.

The loop's clock counts whole seconds, so the FINAL goes out up to a second after the moment. In
that second the rules are already closed and the pages still ask: the safe side.

### What the answers are

| Answer | before the moment | once final |
|---|---|---|
| `GET /s` | `11<V>` ..., `max-age=5` | `13<V>` ..., `max-age=86400` (the head 4 B longer) |
| `GET /s/<V>` (nothing new) | `204`, no body, `max-age=5`: 60 B | `200`, body `12<V>\n`, `max-age=86400`: 87 B at a two-digit version (head 82, body 5) |
| `GET /s/<N>`, N < V | `10<V>` and the changes, `max-age=5` | `12<V>` and the changes, `max-age=86400` |
| `GET /s/<N>`, anything else | the full state of `GET /s` | the same, final |
| `GET /` | the page with `11<V>` inside, `max-age=0, s-maxage=1` | the page with `13<V>` inside, `max-age=86400`; its `304` is 105 B instead of 113 B |

`/s/<V>` is no longer a 204 because a page must learn FINAL from the server, not from its own
clock: a phone with a wrong clock can then neither stop too early nor ask for ever. The page side
already exists (`fin` in `static/js/state.js`): FINAL in any answer (or in the page itself) ends all
asking. A day of caching is safe for every one of these answers because none of them can become
wrong; an answer cached from before the moment is at most 5 s old and its next question brings
the FINAL.

### What it costs once everything is closed

| | before the moment | once final |
|---|---|---|
| an open tab, per hour | 12 questions (15 in its first hour), 517 B each on the wire | one question, the one answered FINAL, then **0** |
| a new visitor | `GET /` from the origin, or from a cache for at most 1 s | `GET /` from any cache for a day, then **0** questions: the page holds FINAL |
| a returning visitor (browser copy) | revalidation every visit: 304 (113 B) or the new page | no request at all for a day, then one 304 of 105 B |

### The checks

- `prepare_marks_the_final_state` (`src/store.rs`): the flags, bodies, cache lifetimes and the
  87 B of "nothing new" once final; `final_at_is_when_the_last_rule_closes`: the boundary of the
  rules; `the_final_moment_is_published_once`: `close_if_due` one minute and one second before
  (nothing), at the moment (published, same version), after (nothing more), then every public
  change refused with its own code and a new account accepted.
- `test/e2e.py`, "one minute before the final moment", "the final moment" and "one minute after":
  a server started with `FAKE_NOW=2027-04-16T07:59` takes a registration, an edit and a
  cancellation and answers without FINAL; it runs while the other sections do and turns final by
  itself when its clock passes 08:00 (FAKE_NOW has whole minutes, so this takes up to 60 s of
  real time, hidden behind the other sections); then every answer above is checked on it and on a
  server started at 08:01, and every change is refused.
- `./scripts/dev.sh front sync`, part C: a page loaded from that 07:59 server; when the server's
  own clock has passed the moment the page's next question is answered `12<V>` by the server, and
  after it there is not one question or timer in an hour of touches, returns and events.

## Why lines and not binary

Measured on names from `data/citizens.csv`, 90 places (before VIP places existed):

| Format | raw | gzip -9 | brotli 11 | added to the gzipped page |
|---|---|---|---|---|
| JSON (`/api/state`) | 2,646 | 899 | 777 | n/a (separate request) |
| Binary as base64 (needed to embed binary in HTML) | 2,247 | 1,188 | 1,143 | +1,298 |
| Raw binary (bit-packed, 3 B + name per entry) | 1,685 | 822 | 729 | cannot be embedded |
| Lines (this format) | 1,896 | 787 | 688 | +822 |

The page will carry the full state inside it, so the size inside the gzipped page decides. Binary
would need base64 to sit in HTML and would then be 476 bytes larger after gzip; it would also need
`atob`, `DataView` and `TextDecoder` in the page, and it cannot be read with `curl`. For one
change the formats are within one byte of each other (27 B against 26 B). The owner chose text;
the binary rows are the recorded reason, nothing that is built.

## The test vectors

`test/state_vectors.txt` lists cases. Each starts from an empty server, applies `put <num> <code>
<name>`, `edit <old> <num> <code> <name>` and `remove <num>` lines (each is one change, so the
version is their count), optionally `skew <seconds>`, may ask `since <N> <message>` (the exact body
of `GET /s/<N>` at that point, `(nothing)` for the 204), and ends with `full <message>`: the exact
body of `GET /s` for that state, with a line feed written as `\n` (and a tab as `\t`, a backslash
as `\\`). The cases: empty; three registrations; a cancellation; a put that keeps its place; a
name with a tab; a name with `<` and `&`; the longest name in `data/citizens.csv` (22 bytes); VIP
places; the test clock; an edit to another race (remove and put, the entry goes to the end);
changes that are not shorter than the full state (the answer is the full state).

- `vectors_match_the_encoder` in `src/wire.rs` encodes each case and compares byte for byte.
- "the Python decoder passes the shared vectors" in `test/e2e.py` decodes each message and
  compares the list, the races, the version and the skew; a `since` message is applied to the
  list as it was at version N.
- "the page's decoder passes the shared vectors (node)" in `test/e2e.py` runs `test/page_decoder.js`,
  which evaluates `static/js/state.js` itself (not a copy) and applies every message with its
  `apply`. Without `node` on the PATH it prints a skip line.

## The page's decoder

`static/js/state.js` keeps the copy: `ver` (the version, -1 before the first answer), `cfg` (one
`[capacity, start, offset, vip]` per race), `skew`, `fin`, and `entries`, a `Map` from start number
to `{num, r, v, n}`. A `Map` keeps the order in which keys were first set, and `set` on a key it
holds keeps its place, so a `put` replaces in place or appends, a `remove` is `delete`, and the
order is the server's list without any sorting. A full state is the same thing with RESET: clear,
read the config line, put every runner.

`apply(text)` returns `true` when the message reset the copy or touched a runner, `false` for
"nothing new" (the empty body of a 204, or a header alone, such as the change of a new account), and
`null` when the first character is not `1`. `ask()` runs at start (the element `s0` if it exists
and has text, #71, otherwise `GET /s`) and then when the schedule below says so (`GET /s/<ver>`), and redraws only after
`true`: the coins (`cap`, `vcap` from the config line, `taken` and `vtaken` counted from the codes),
the list (rows kept in place, #106), the button and "my registrations" (`redraw`). `null` writes `OSVEŽI
STRANICU` in the info line and stops asking; a failed request (no connection, or a status that is
not 2xx) writes `NEMA VEZE SA SERVEROM`. FINAL also stops the questions.

An answer of changes fits only the version it was asked from: when the copy has moved while the
question was under way, the answer is dropped instead of being applied over a newer list, with one
exception, the visitor's own change (next section). `ask(1)` is a question for a copy that is known
to be behind: it asks with `cache: 'no-cache'`, because the browser may keep a 5 s old "nothing
new" for the same URL (`Cache-Control: max-age=5`), and if its answer is dropped it asks again
from the newer version at once instead of waiting for the timer.

## The visitor's own changes

The answer to the visitor's own action already holds everything the page needs, so the page
updates its copy itself and sends nothing more (#41). Every action that changes the state answers
with `"v"`, the version that change made: the journal's sequence number returned by the append
(`App::commit`), the same number the header of the line format carries. The registration in the
answer (with its QR matrix, receipt reference, fee flag and shirt) is the visitor's own copy of
it; the page never stores it anywhere but in memory.

| Action | Answer (added by #41) | What the page changes itself |
|---|---|---|
| `POST /api/register` | `"v"` | puts the registration into the copy and into `held` (the cookie's registrations) |
| `POST /api/mine/cancel`, `POST /api/account/reg/cancel` | `{"ok":true,"v":N}` | removes the number from the copy, from `held` and from the account's list |
| `POST /api/account/reg` | `"v"` | puts it into the copy and into the account's list |
| `POST /api/account/reg/edit` | `"v"`, or none when nothing changed | another race: removes the old number and puts the new one at the end, as the server's list does; the shirt alone: nothing public |
| `POST /api/account/register` | `"registrations"` and `"v"` (a change with nothing public) | the account's list |
| `POST /api/account/login` | `"registrations"`, the body of `GET /api/account/me` | the account's list |
| `POST /api/account/logout` | unchanged | forgets the account's list |

The page holds version `ver` when the answer with version `v` arrives (`own` in
`static/js/state.js`). Three cases:

1. **`v` is `ver + 1`: the next version.** The visitor's change is the only one since the copy was
   made, so the copy with the change applied is exactly the server's state of version `v`: apply
   it, set `ver = v`, redraw. No question. The page remembers that it reached `v` by its own change
   alone (`lone = v`).
2. **`v` is further ahead.** Other visitors changed the state between `ver` and `v`, and the page
   has not seen those changes. It must not apply its own change now: a `put` would stand in front
   of the earlier registrations in the list, and the copy would claim version `v` without them.
   It keeps `ver` and asks `GET /s/<ver>` at once, past the browser's cache (`ask(1)`); that answer
   holds the other changes and its own, in the server's order. This is the one case in which an
   own action costs a second request, and it brings news the page needs anyway. An action that
   changed nothing public (a sign-up, an edit of the shirt alone) only advances `ver` in case 1 and
   asks nothing otherwise: nothing it holds is wrong, and the timer brings the other changes.
3. **`v` is `ver` or less.** An answer to a question overtook the action's answer and the copy
   already holds the change. Nothing to apply.

In every case the private part (the registration, or its removal) goes into the visitor's own
registrations first, and the next question is planned `BASE` later, as after any change.

**An answer to an older question that arrives after the action.** A question asked from version
`b` may be under way while the action is answered. Two cases:

- The copy moved by the visitor's own change alone (case 1: `ver = lone = b + 1`) and the answer
  reaches at least `ver`. Then the server answered after the change, so the answer's first change,
  `b + 1`, is the visitor's own, and applying it again changes nothing: a `put` of a number the
  copy holds keeps its place, which is the right place (the change was appended to a copy of
  version `b`, as the server appended it), a `remove` of a missing number does nothing, and an edit
  is a `remove` of a missing number and a `put` that keeps its place. The changes after it are new
  and go behind it. The answer is applied.
- Anything else (the copy moved by another answer, or by more than one change, or the answer is
  older than the copy): the answer is dropped. Applying it could bring back a runner that a newer
  change removed. Dropping loses nothing: the next question asks from the newer version, and while
  the copy is still below the highest version an own action was answered with (`goal`), the
  dropped question past the cache is asked again at once from the newer version. (Chromium holds
  a second request for a URL until the first one is answered, so in the harness the timer's late
  answer can arrive before the page's own question: it fits, and the own question is dropped and
  asked again. Either order ends in the server's state.)

**The visitor's own registrations.** `GET /api/mine` is asked once, at load, and only on a device
that registered (`hasMine`, #71); `GET /api/account/me` once at load on a device that logged in.
After that the answers to the actions keep both lists. The public messages keep them right
against changes made elsewhere:

- a number of the visitor's that a message removes (a cancellation with the receipt code on another
  device, or an edit elsewhere that moved it) is dropped from `held` and from the account's list;
  the button `MOJ QR` goes back to `PRIJAVA` with no private request;
- a runner put under the account's own name whose number the account's list lacks may be the
  account's registration made elsewhere: the page asks `GET /api/account/me` once;
- if the copy lacks a number of the visitor's (at load, or after logging in), the copy is behind:
  the page asks `ask(1)` at once (unless such a question is already under way, `ver < goal`);
  after that question an own number still missing is gone. A dropped answer touches neither list.

The requests a visitor's page sends for each action, from the harness's proxy log
(`./scripts/dev.sh front sync`, part B; the device holds registrations by its cookie, so the
page before #41 also asked `/api/mine`):

| Action | before | after |
|---|---|---|
| register as a guest | 3: the POST, `GET /s/<N>`, `GET /api/mine` | 1: the POST |
| cancel from the list | 3: the POST, `GET /s/<N>`, `GET /api/mine` | 1 |
| log in | 4: the POST, `GET /s/<N>`, `GET /api/mine`, `GET /api/account/me` | 1 |
| register through the account | 4 | 1 |
| an edit to another race | 4 | 1 |
| cancel through the account | 4 | 1 |
| log out | 3: the POST, `GET /s/<N>`, `GET /api/mine` | 1 |
| register while another visitor registered just before | 3 | 2: the POST, `GET /s/<N>` |

The answers grew by `,"v":N`, 5 B plus the digits of the version (6 B at version 1 to 9, 8 B
at 100 to 999), for registering, cancelling, registering through the account, editing and
cancelling through the account. Logging in grew by `,"registrations":[...]`, the list it saves a
`GET /api/account/me` for: 19 B with none, 269 B with one registration (its QR matrix is 126 of
them); a sign-up by the same list and the version, 25 B with none.

`./scripts/dev.sh front sync` checks the page against a live server (docs/CLIENT_COST.md).

## When the page asks

Almost every answer is "nothing new", so the cheapest question is the one not sent. Until #40 a
visible tab asked every 15 s for as long as it was open: 240 questions an hour, whether anybody
looked or not. Now the page asks often while something happens or somebody is there, less and
less often while nothing happens, and never from a hidden tab. The code is the end of
`static/js/state.js` (`later`, `plan`, `wake`, `here`), the end of `ask`, one line in `sync`
(`static/js/clock.js`) and one line in `static/js/boot.js`.

### Three constants and three variables

| Name | Value | Meaning |
|---|---|---|
| `BASE` | 15 s | the wait after an answer that changed something: the 15 s the page always waited before, so a change is seen as quickly as before and a tab in use asks no more often than before |
| `CAP` | 300 s | the longest wait |
| `FRESH` | 5 s | a question younger than this is fresh enough: the visitor who comes back is not asked for a new one. 5 s is also how long any cache may keep an answer (`Cache-Control: max-age=5`), so asking more often could not see more. |
| `wait` | `BASE` at first | the current wait, before the jitter |
| `poll`, `due` | | the one pending timer (0: none), and when it fires |
| `asked` | | when the last question was sent |

Every timer is planned as `wait * (0.5 + Math.random())`, 0.5 to 1.5 times the wait. Pages that
were loaded in the same second (after a link was shared, or after the server restarted) therefore
drift apart instead of asking together for ever. `fin` (FINAL, or a format the page does not know)
ends everything.

### The state machine

The page is always in one of three states: **waiting** (visible, a timer is pending), **hidden**
(no timer) or **finished** (`fin`: no timer, no question, ever). There is one function that sets
the timer, `later(ms)`: it clears the old timer first, so there is never more than one, and it
sets no timer when the tab is hidden or `fin` is set.

| Event | What the page does |
|---|---|
| the page loads | asks `GET /s`; the answer plans the first question 7.5 to 22.5 s later |
| a question is sent (`ask`) | `asked = now`, and the next question is planned at once with `CAP` (`later(CAP)`); the answer replaces that plan. A request that never returns (a dead connection) therefore cannot stop the page: after at most `CAP` it asks again. |
| an answer that touched a runner, or the reset of a full state | `wait = BASE`, plan |
| "nothing new": a 204, or a message with the header alone (such as a new account) | `wait = min(2 * wait, CAP)`, plan |
| an error (no connection, a status that is not 2xx) | the same as "nothing new": the wait doubles, so a server in trouble is asked less, not more |
| after any answer, no open race has a free regular place | `wait = CAP`: a full or closed race changes only by a cancellation, rarely |
| the visitor's own action (register, cancel, edit, log in, log out) | no question when the answer's version is the next one (or no change was public): the page applies it itself (`own`, "The visitor's own changes"); `wait = BASE`, plan. When other changes came first: asks at once past the browser's cache (`ask(1)`), and its answer counts as a change: `wait = BASE` |
| the tab becomes hidden | the timer is cleared; nothing is asked |
| the visitor is back (`wake`): the tab becomes visible, the popup opens or closes, the first screen comes into view or leaves it (these three through `sync`, the same signal that starts and stops the 8 Hz clock), `online`, `pageshow` (also back from the back-forward cache) | `wait = BASE`; if the last question is older than `FRESH`, ask now (and its answer plans), otherwise plan from `BASE` |
| somebody is here (`here`): a touch or a key (`pointerdown`, `keydown`) | never a question. `wait = BASE`, and if the pending timer fires later than a new jittered `BASE` (7.5 to 22.5 s), it is brought forward to that; otherwise it stays. Typing a name is ten keys and not one question. |
| an unknown format or FINAL | `fin`: the timer is cleared, and `ask` returns at once from then on |

Why the page cannot stop asking by mistake: while the tab is visible and `fin` is not set, every
path ends in `later` with a delay, so exactly one timer is pending. `ask` plans `CAP` before it
sends; every answer, change or not, error or not, calls `plan`; `wake` either asks or plans. The
only paths that leave no timer are a hidden tab, which every return to the tab wakes, and `fin`,
which is meant to be final. `here` cannot break this: it changes the timer only when one is
pending, and then only through `later`. Nor can a stream of touches postpone the questions for
ever: a touch only ever brings the timer forward, never pushes it back, so the pending question
fires at the latest when it would have fired without the touches.

### The schedule, measured

With no change, the waits are 15, 30, 60, 120, 240, 300, 300 ... s, each 0.5 to 1.5 times that.
On average the questions come at 15, 45, 105, 225, 465, 765 ... s after loading: 15 in the first
hour, then 12 an hour; a two-minute visit asks 3 times (8 before). `./scripts/dev.sh front cost`
counts them in the page itself, on a simulated clock with the jitter fixed at 1.0
(`test/front_sync.js`, docs/CLIENT_COST.md):

| A tab, for one hour | before (every 15 s) | after |
|---|---:|---:|
| left alone, visible (from loading) | 240 | 15 |
| hidden | 0 questions, 240 timer wake-ups | 0 questions, 0 wake-ups |
| touched every 2 s (somebody using it all the time) | 240 | 226 |

No kind of visitor costs more than before. A tab in use keeps its timer within one `BASE` (on
average every 15 s and a little more, because after an answer with nothing new the wait is twice
`BASE` until the next touch brings it forward), so a change reaches it as quickly as before. A tab
that is forgotten but visible, which is most of the open tabs at any moment, asks 12 times an
hour instead of 240; it may then be up to 300 s behind until it is touched, and coming back to it
(the tab, the popup, the first screen) asks at once.

`./scripts/dev.sh front sync` checks every row of the table above in a live page (part B of the
run): the first question 7.5 to 22.5 s after loading without a Referer, eight waits in a row that
double up to `CAP` with the jitter inside 0.5 to 1.5, `BASE` after a change, a doubled wait after a
header alone, nothing for an hour while hidden, one question at once on becoming visible, on
`online` and on `pageshow`, no question from twenty touches and keys but the far timer brought
forward to `BASE`, never pushed back by more touches, and still no question from a touch after
`FRESH`, the popup, the visitor's own actions (a guest's registration and cancel, logging in, a
registration through the account, an edit to another race, a cancel through the account, logging
out: each exactly its one request in the proxy's log, the copy equal to the server's, the own
registrations as the server holds them, `BASE` after), an own registration two versions ahead
(one question past the cache), a question that overtakes it in each direction (the proxy holds it
before or after the server answers: dropped, or applied over the own change, and the copy is the
server's in both), `CAP` when no race is open, and
after FINAL not one question or timer in an hour of touches, returns and events. Part A ends with
a message in an unknown format: the page shows `OSVEŽI STRANICU` and asks nothing more.

### One question on the wire

The question is `fetch('/s/<ver>', {referrer: ''})`: no custom header, the default cache mode, and
not `credentials: 'omit'`. Browsers keep requests without credentials in a separate pool of
connections, so behind a CDN that would cost a second TLS connection; and nothing would be saved,
because the cookies have `Path=/api/mine` and `Path=/api/account` and are never sent with `/s`.

Measured by `./scripts/dev.sh front cost`: the request as headless Chromium sent it to the
harness's proxy (HTTP/1.1, `Host: 127.0.0.1` with a five-digit port, 15 characters), sent again to
the server over a raw socket to weigh the answer:

| | before | after |
|---|---:|---:|
| request (request line and 13, then 12, headers) | 491 B | 457 B |
| answer, nothing new (`204`) | 60 B | 60 B |
| one question in all | 551 B | 517 B |
| a tab left alone, first hour | 240 x 551 = 132,240 B | 15 x 517 = 7,755 B |

What the page can and cannot remove from the request:

| Header | Sent | Why |
|---|---|---|
| `Referer` | no longer (-34 B here) | the one header a page can drop: `referrer: ''`. The server never reads it. |
| `Cookie` | no | the session cookies have `Path=/api/mine` and `Path=/api/account` |
| `If-None-Match` | no | `/s` answers carry no `ETag`; the version in the URL is the validator |
| `Origin` | no | a same-origin `GET` does not send it |
| `Host`, `Connection` | yes | HTTP/1.1 requires `Host`; both are set by the browser, not the page |
| `User-Agent`, `Accept-Encoding` | yes | forbidden to scripts: the browser always sends them |
| `sec-ch-ua`, `sec-ch-ua-mobile`, `sec-ch-ua-platform`, `Sec-Fetch-Site`, `Sec-Fetch-Mode`, `Sec-Fetch-Dest` | yes | every `Sec-` header is the browser's own; sent to secure origins (HTTPS, or localhost as here) |
| `Accept`, `Accept-Language` | yes | a script may replace them but not remove them, and a replacement is a custom header that saves 3 bytes at most |

The path is already as short as it can be (`/s/` and the version). Over HTTP/2 or HTTP/3 behind a
CDN the headers are compressed against the previous request of the connection, so a repeated
question costs far less than these 457 B; the table is the honest upper bound of HTTP/1.1.

## Measured: what one visitor costs

The answer to "what does one visitor cost the server, and how do you know?", situation by
situation, before the roadmap (the page and server of `docs/BASELINE.md`, commit d738b4b) and
now. Bytes are HTTP bytes on the wire: "up" is every byte of the requests, the request line, the
headers and the body exactly as the browser sent them; "down" is every byte of the server's
answers, head and body. TCP and IP are counted separately at the end.

### How the numbers were taken

Every "now" number comes from one of two commands, both a real browser (headless Chromium
153.0.8010.52, 390x844, HTTP/1.1, `Host: 127.0.0.1` and a five-digit port, 15 characters)
talking to the real server through the harness's proxy, whose log is the instrument
(`test/front.py`, `Proxy.wire`): the proxy keeps every request as the browser sent it, forwards a
POST byte for byte and counts the answer, and sends a GET once more, byte for byte, to weigh the
answer the browser would get (the copy it forwards lacks `Accept-Encoding`, so that it can read
the page).

- **`front cost`** (`./scripts/dev.sh front cost`): questions per hour and per visit, counted in
  the page on a simulated clock with the jitter fixed at 1.0 (`asks_*`); the weight of one
  question (`ask_req_bytes`, `ask_resp_bytes`); the browser's `GET /` (`page_req_bytes`), and the
  server's answer to it with no registrations, with 46 and with every place taken
  (`page_resp_empty`, `page_resp_46`, `page_resp_full`); and the requests the old page made,
  sent by the same browser with the same calls (`old_*`, `legacy` in `test/front_sync.js`).
- **`front sync`** (`./scripts/dev.sh front sync`): the requests of every one of the visitor's own
  actions (part B, `weight:` under each step), the first load (part B), the question the server
  answers FINAL and the hour after it, and a page loaded after the moment (the part printed as `C: FINAL from the server's clock`).

On the simulated clock an hour of questions passes in real milliseconds, so the browser answers
most of them from its 5 s cache and the proxy sees only a few. In real time they are at least
7.5 s apart and every one reaches the server. The bytes of an hour are therefore the count from
the page times the weight of one question, both measured; the product is marked computed.

Taken on the `src/` and `static/` of a1f296e (main with #42), laptop loopback, 2026-12-22. Other
work on the page moves its size by a few hundred bytes from commit to commit; the request counts
do not move. Three runs of `front cost` gave the same value for every key used here.

"Before" is `docs/BASELINE.md` where it measured the number (**B**), the request count read from
the page of d738b4b (**code**), the request as today's browser sends the same `fetch` (**M**, from
`front cost`'s `legacy` step), or reconstructed (**R**, with the method in the cell). "Now" is
measured (**M**) unless it says computed (**C**).

### At a glance

| Situation | before: requests, up + down | now: requests, up + down |
|---|---:|---:|
| first visit, every place taken | 3, 39,817 B | 1, 20,743 B |
| an hour of a tab nobody touches (the first hour) | 240, 145,200 B | 15, 7,755 B |
| an hour of a tab in use | 240, 145,200 B | 226, 116,842 B |
| a two-minute visit, every place taken | 11, 44,657 B | 4, 22,294 B |
| one registration as a guest, the page open | 3, not all measured | 1, 1,796 B |
| one registration through an account (log in, register) | did not exist | 2, 2,777 B |
| an hour after everything has closed | 240, 145,200 B | 0 |

### A first visit

| | requests | up | down |
|---|---|---:|---:|
| before, empty | 3 (code): `GET /`, `GET /api/state`, `GET /api/mine` | 635 + 496 + 495 = 1,626 (M) | 35,277 (B) + 432 (R) + 110 (M) = 35,819 |
| before, every place taken | 3 (code) | 1,626 (M) | 35,277 (B) + 2,804 (B) + 110 (M) = 38,191 |
| now, empty | 1: `GET /` (M, `front sync` part B) | 635 (M) | 19,179 (M) |
| now, every place taken | 1 | 635 (M) | 20,108 (M) |

The old page asked `/api/mine` on every device that had never answered "none" before
(`hasMine` was true while `localStorage` was empty). The page was sent uncompressed (35,125 B of
body, 152 of head). The empty `/api/state` was not in `docs/BASELINE.md`: 432 B is today's answer
(410 B, `old_state_resp_empty`) plus the 22 B of head that #99 removed (157 B against 135 B, "The
answer to GET /s" above); the body may have differed by a few bytes. 110 B is today's `[]` of
`/api/mine`; the baseline's head was longer (before #99) and was not measured. The 635 B of the
browser's `GET /` do not depend on the server, so they hold for both columns.

### An hour of a tab nobody touches

| | questions | up | down | in all |
|---|---:|---:|---:|---:|
| before | 240 (code: `setInterval` of 15 s while visible) | 240 x 531 (R) = 127,440 | 240 x 74 (B) = 17,760 | 145,200 (C) |
| now, the first hour from loading | 15 (M, `asks_h_idle`) | 15 x 457 (M) = 6,855 | 15 x 60 (M) = 900 | 7,755 (C) |
| now, every later hour | 12 (C, one per `CAP` of 300 s) | 5,484 | 720 | 6,204 (C) |
| hidden, before / now | 0 / 0 questions (code / M, `asks_h_hidden`); the 15 s timer still woke 240 times an hour (M by #40 on the page before it, docs/CLIENT_COST.md), the new page's 0 times (M, `wakes_h_hidden`) | | | 0 |

531 B is the old question: `GET /api/state` as this browser sends the same `fetch` (496 B, M,
`old_state_req_bytes`, with a Referer the old page did not suppress) plus the 35 B of the
`If-None-Match` header that revalidation adds. That header is reconstructed: through the
harness's proxy Chromium 153 did **not** revalidate (`old_poll_inm` false, in all three runs) and
got the whole state again, 1,618 B at 46 runners (`old_poll_resp_bytes`), although the answer
carries an `ETag` and `Cache-Control: no-cache`, as the baseline's did. The proxy answers the
browser in HTTP/1.0 (Python's `http.server`), which may be the reason; it is not settled. If a
real browser behaved the same at the baseline, the old hour was 240 x (496 + 2,804) =
792,000 B at full state, not 145,200; the table keeps the 304 of `docs/BASELINE.md`, the
smaller and safer number for "before". The page no longer asks `/api/state`, so nothing now
depends on it.

### An hour of a tab in use (touched every 2 s, nothing changes)

| | questions | up | down | in all |
|---|---:|---:|---:|---:|
| before | 240 (code) | 127,440 (R) | 17,760 (B) | 145,200 (C) |
| now | 226 (M, `asks_h_active`) | 226 x 457 = 103,282 | 226 x 60 = 13,560 | 116,842 (C) |

A change in that hour makes its one answer 100 B instead of 60 ("The answers byte by byte"), and
the wait after it is `BASE`, which a tab in use already has.

### A two-minute visit, every place taken

| | requests | up | down |
|---|---|---:|---:|
| before | 3 + 8 questions = 11 (code) | 1,626 + 8 x 531 = 5,874 (R) | 38,191 + 8 x 74 = 38,783 (B, R) |
| now | 1 + 3 questions = 4 (M, `asks_2min`) | 635 + 3 x 457 = 2,006 (C) | 20,108 + 3 x 60 = 20,288 (C) |

A five-minute visit asks 4 times (M, `asks_5min`): `GET /` and 4 questions, 2,463 B up and 20,348
B down (C), where the old page asked 20 times.

### One registration as a guest (the page already open)

| | requests | up | down |
|---|---|---:|---:|
| before (d738b4b) | 3 (code): `POST /api/register`, then `load()`: `GET /api/state` (200, the state changed) and `GET /api/mine` | the POST not measured; 496 + 495 = 991 for the two others (M) | not measured; `/api/state` alone was up to 2,804 B (B, full state) |
| before #41 | 3: the POST, `GET /s/<N>`, `GET /api/mine` (proxy log, "The visitor's own changes") | | |
| now | 1: `POST /api/register` (M, `front sync` part B) | 703 (M) | 1,093 (M) |
| now, another visitor registered just before | 2: the POST and one `GET /s/<N>` past the cache (M) | 1,187 (M) | 1,217 (M) |
| now, cancelling it from the list | 1: `POST /api/mine/cancel` (M) | 671 (M) | 175 (M) |

The answer of 1,093 B carries the QR matrix and the version. Before, the QR code needed one more
request the first time the visitor opened it: `GET /qr.js`, 20,387 B of body (B); now none.

### One registration through an account

Accounts did not exist at the baseline; before #41 every action of an account cost 4 requests
(the POST, `GET /s/<N>`, `GET /api/mine`, `GET /api/account/me`).

| Now (M, `front sync` part B) | requests | up | down |
|---|---|---:|---:|
| log in | 1: `POST /api/account/login` | 657 | 546 |
| register (VIP) | 1: `POST /api/account/reg` | 689 | 885 |
| together | 2 | 1,346 | 1,431 |
| an edit to another race | 1 | 690 | 879 |
| cancelling | 1 | 675 | 128 |
| log out | 1 | 664 | 192 |

### An hour after everything has closed

| | requests in that hour | up | down |
|---|---|---:|---:|
| before | 240 (code: the old page had no final state and asked for ever) | 127,440 (R) | 17,760 (B) |
| now, a tab open across the moment | the one question the server answers FINAL, then 0 in an hour of touches, returns and events (M, `front sync`, FINAL from the server's clock) | 456, then 0 | 86, then 0 |
| now, a visitor who arrives after the moment | `GET /`, then 0 in an hour (M, the same part) | 635, then 0 | 19,227 (3 runners), then 0 |

So once the last race has closed, an open tab costs the server nothing, for every hour and day
after, where the old page cost 145,200 B an hour for as long as it stayed open.

### TCP and IP, and what one request costs on a link

The server answers one request per connection, so every request above is also one TCP connection:
10 packets for a small exchange (measured on loopback, `packets_fixed` in docs/COST_MODEL.md),
536 B of IPv4 and TCP headers (computed: 10 x 52 + 16). One question is then 457 + 60 + 536 =
1,053 B on the link (C), and the idle first hour 15 x 1,053 = 15,795 B (C) against
240 x (605 + 536) = 273,840 B before (C). A request saved saves its 536 B as well as its bytes.

### What was not measured, and what it would add

- **A real network.** Everything ran on loopback: no loss, no retransmission, no Ethernet
  framing (38 B per frame with preamble and gap), IPv4 only (IPv6 adds 20 B per packet). The TCP
  and IP bytes above are computed from loopback packet counts. A real network adds time (two round
  trips per request on a new connection), not HTTP bytes; the public test's uplink speed is not
  known, so docs/COST_MODEL.md still assumes 100 Mbit/s.
- **A real phone, or another browser.** Only headless Chromium on Linux was observed. Chrome on
  Android sends the same headers with other values (`sec-ch-ua-mobile: ?1`, a platform of
  `"Android"`, a different User-Agent), a few bytes either way; Safari sends no `sec-ch-ua`
  headers, so its question is smaller (estimate, over 100 B less). A phone also freezes tabs in
  the background more readily than a desktop, which can only lower the questions per hour. The
  `Host` of the public test is a domain, not `127.0.0.1:` and a port: each request grows or
  shrinks by the difference in length.
- **TLS in front of the tunnel.** The visitor talks HTTPS (HTTP/2 or HTTP/3) to the tunnel's
  edge, not HTTP/1.1 to the server: a TLS handshake with the certificate chain on each new
  connection (a few kilobytes, estimate), then one connection for many requests with the headers
  compressed against the previous request (HPACK, QPACK), so a repeated question costs the visitor
  far less than 457 B. The edge talks to the tunnel daemon, and the daemon to the server over the
  virtual link in HTTP/1.1, with headers of its own added to every request (the visitor's address,
  a request id, the forwarded scheme: a few hundred bytes, estimate). The server's own link
  therefore carries somewhat more than the tables above, and the visitor's less. None of this has
  been captured; `deploy/tunnel.sh` and a capture on `d2tap0` (docs/DEPLOYMENT.md) can measure the
  server's side during the public test.
