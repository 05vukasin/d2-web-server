# The application protocol

What goes over the network between the page (the client) and the server. The request reader and
its limits are explained in [HTTP.md](HTTP.md), the short line format of `GET /s` in
[STATE-PROTOCOL.md](STATE-PROTOCOL.md), and how to watch all of it in Wireshark in
[CAPTURE.md](CAPTURE.md).

## Transport

- **TCP**, then **HTTP/1.1** on it (`HTTP/1.0` requests are accepted too). The server listens on
  `ADDR`, default `127.0.0.1:7878`.
- **One request per connection.** Every answer carries `Connection: close` and the server closes
  the socket right after it (the event loop, `src/event_loop.rs`).
- **Requests** are `GET`, `HEAD` or `POST`. A `POST` body is a form,
  `application/x-www-form-urlencoded` (`name=Ana%20Petrovi%C4%87&race=21`), read by
  `Request::form_value`. Identity travels in cookies only, never in the URL.
- **Answers** of the API are JSON (`application/json`, no `charset`: RFC 8259 section 11 defines
  none, JSON is UTF-8); receipts are `text/plain; charset=utf-8`; the page is HTML. Every answer
  has `Content-Length`, except a `304` and a `204`. Errors that are not JSON codes (unknown path,
  wrong method, a refused request) have no body: `Content-Length: 0`, and on `405` the `Allow`
  header (docs/HTTP.md).
- **The head is as short as RFC 9112 allows** (#99): no reason phrase (`HTTP/1.1 200 ` and CR LF,
  the space after the code is required) and no space after the colon of a header.
- **Limits** (`src/request.rs`, `src/event_loop.rs`): head 4,096 B (`MAX_HEAD`, else `431`), body
  2,048 B (`MAX_BODY`, else `413`), the whole request within 5 s of accept (`DEADLINE_SECS`, closed
  between 5 and 6 s without an answer), and each write the client accepts gives the answer 5 s more. Malformed: `400`; any
  `Transfer-Encoding`: `501`; another HTTP version: `505`. Unknown path `404`, wrong method `405`,
  both with a plain-text body.
- **Errors of the API** are `{"error":"<code>"}` with the status of the table below. The API never
  sends a sentence; the page turns the code into Serbian text.

## The greeting

HTTP is client-first, so there is no message before the first request. The client's first request
is `GET /`; its answer, `200 OK` and the page, is the greeting and holds the menu: the races with
their free places (from `GET /api/state`, asked right after), PRIJAVA, MOJE PRIJAVE, ULAZ and
NOVI NALOG. A client that cannot connect shows "NEMA VEZE SA SERVEROM".

## Endpoints

Fields are form fields of the `POST` body. "Own" registration objects carry `qr` (the QR matrix);
the lookup's do not.

| Request | Fields | Success | Errors | Cookie |
|---|---|---|---|---|
| `GET /` | | `200` the page (gzip when `Accept-Encoding` allows), `ETag`, `304` on a match | | |
| `GET /api/state` | | `200 {"races":[{"km","start","local","capacity","taken"}...],"vip":5,"list":[[num,"name",race,(1 if VIP)]...]}` (`"skew"` with `FAKE_NOW`), `ETag`, `304` | | |
| `GET /s` | | `200` the same state as lines ([STATE-PROTOCOL.md](STATE-PROTOCOL.md)) | | |
| `POST /api/register` | `name, jmbg, email, race, shirt` | `201 {"registration":{...},"code":"<32 hex>","receipt":"...","v":<version>}` | `400 bad_race, bad_shirt, bad_jmbg, bad_email`; `403 not_verified`; `409 closed, full, day_taken`; `500 storage` | sets `p<num>` |
| `GET /api/mine` | | `200 [registration...]` for every valid `p<num>` cookie | | reads `p<num>` |
| `POST /api/mine/cancel` | `num`, optional `code` | `200 {"ok":true,"v":<version>}` | `400 missing_num`; `403 missing_code, bad_code`; `409 cancel_closed`; `500 storage` | reads and deletes `p<num>` |
| `GET /api/mine/receipt/<num>` | | `200` text file `potvrda-<num>.txt`, with the code | `403` / `404` plain text | reads `p<num>` |
| `POST /api/lookup` | `jmbg, email` | `200 [registration...]` without `ref` and `qr` | `400 bad_jmbg, bad_email` | |
| `POST /api/account/register` | `username, password, name, jmbg, email` | `201 {"account":{"username","name"},"registrations":[...],"v":<version>}` | `400 bad_username, bad_password, bad_jmbg, bad_email`; `403 not_verified`; `409 username_taken, jmbg_taken`; `503 accounts_full`; `500 storage` | sets `s` |
| `POST /api/account/login` | `username, password` | `200 {"account":{...},"registrations":[...]}`, the body of `me` | `403 bad_login`; `500 storage` | sets `s` |
| `POST /api/account/logout` | | `200 {"ok":true}`, always | | deletes `s` |
| `GET /api/account/me` | | `200 {"account":{...},"registrations":[...]}` | `401 no_session` | reads `s` |
| `POST /api/account/reg` | `race, shirt`, optional `package` (`regular`, `vip`) | `201 {"registration":{...},"receipt":"...","v":<version>}` | `401 no_session`; `400 bad_race, bad_shirt, bad_package`; `409 closed, full, day_taken`; `500 storage` | reads `s` |
| `POST /api/account/reg/edit` | `num, race, shirt` | `200 {"registration":{...},"receipt":"...","v":<version>}` (no `"v"` when nothing changed) | `401 no_session`; `400 missing_num, bad_race, bad_shirt`; `404 no_registration`; `409 edit_closed, closed, full, day_taken`; `500 storage` | reads `s` |
| `POST /api/account/reg/cancel` | `num` | `200 {"ok":true,"v":<version>}` | `401 no_session`; `400 missing_num`; `404 no_registration`; `409 cancel_closed`; `500 storage` | reads `s` |
| `GET /api/account/receipt/<num>` | | `200` text file `potvrda-<num>.txt`, no code | `401 no_session`; `404 no_registration` | reads `s` |
| `HEAD` of any path | | the `GET` answer's status and headers, no body | | |
| any `POST` with `Sec-Fetch-Site` present and not `same-origin` | | | `403 cross_site`, before anything else | |

A registration object: `{"num":101,"name":"Ana Petrović","race":"21","shirt":"M","vip":false,
"fee":true,"ref":"B79DD7D0","status":"open"}`, plus `"qr"`, when own. The lookup's have neither
`ref` nor `qr`: JMBG and e-mail are enough to ask, so the answer shows status only, not the
payment reference the cash desk accepts. `status` is `open`, `locked`
or `finished`. `"v"` is the version of the public state the change made, the number the line
format carries ([STATE-PROTOCOL.md](STATE-PROTOCOL.md), "The visitor's own changes"): with it and
the registration in the answer the page updates its own copy and asks nothing more. The routes are in `router::route` (`src/router.rs`) and `account_api::route`
(`src/account_api.rs`); the second also adds `Cache-Control: no-store` to every answer.

**Cookies.** `p<num>=<code>; HttpOnly; SameSite=Strict; Path=/api/mine; Max-Age=<until the day
after the race>` proves that this browser made registration `num` (the server keeps only the
SHA-256 of the code). `s=<token>; HttpOnly; SameSite=Strict; Path=/api/account; Max-Age=604800`
is the log-in session. Both get `; Secure` behind an HTTPS proxy. `Max-Age=0` deletes a cookie.

## Four exchanges, byte for byte

Recorded with `curl -v` against a test server on a free port, shown here as port 8080, the port
of [DEFENCE.md](DEFENCE.md). Lines end with CR LF; a status line ends with a space before it. Tokens, references and dates differ in every run.

**The greeting.** `GET /` (the 45,372-byte page body left out), then the state of an empty server:

```
GET / HTTP/1.1                    HTTP/1.1 200 
Host: 127.0.0.1:8080              Connection:close
User-Agent: curl/8.22.0           Content-Type:text/html; charset=utf-8
Accept: */*                       Vary:Accept-Encoding
                                  ETag:W/"b378757b"
                                  Cache-Control:max-age=0, s-maxage=1
                                  Content-Length:45372
```

```
HTTP/1.1 200 
Connection:close
Content-Type:application/json
ETag:"1b85441ea61a9984"
Cache-Control:no-cache
Content-Length:275

{"races":[{"km":"21","start":1807945200,"local":"2027-04-17T09:00","capacity":30,"taken":0},{"km":"10","start":1807977600,"local":"2027-04-17T18:00","capacity":40,"taken":0},{"km":"42","start":1808028000,"local":"2027-04-18T08:00","capacity":20,"taken":0}],"vip":5,"list":[]}
```

**A registration.**

```
POST /api/register HTTP/1.1
Host: 127.0.0.1:8080
User-Agent: curl/8.22.0
Accept: */*
Content-Length: 83
Content-Type: application/x-www-form-urlencoded

name=Marko+Jovanovi%C4%87&jmbg=1206985714747&email=marko@example.rs&race=42&shirt=L
```

```
HTTP/1.1 201 
Connection:close
Content-Type:application/json
Set-Cookie:p301=082f05b05a1f1579e468a4c332955d89; HttpOnly; SameSite=Strict; Path=/api/mine; Max-Age=10159347
Content-Length:867

{"registration":{"num":301,"name":"Marko Jovanović","race":"42","shirt":"L","vip":false,"fee":true,"ref":"531246BC","status":"open","qr":"1fc47f10..."},"code":"082f05b05a1f1579e468a4c332955d89","receipt":"MARATON 2027 - POTVRDA PRIJAVE\n...","v":1}
```

(`qr` and `receipt` shortened here; `qr` is 21 rows of 6 hex digits, [QR.md](QR.md).)

**A refusal.** Ana Petrović already runs the half marathon on Saturday and asks for the 10 km:

```
HTTP/1.1 409 
Connection:close
Content-Type:application/json
Content-Length:21

{"error":"day_taken"}
```

**A log-in.** Body `username=marko&password=lozinka123` (34 bytes):

```
HTTP/1.1 200 
Connection:close
Content-Type:application/json
Set-Cookie:s=485349c43f6f9d9a00f219f7adbf90b6; HttpOnly; SameSite=Strict; Path=/api/account; Max-Age=604800
Cache-Control:no-store
Content-Length:58

{"account":{"username":"marko","name":"Marko Jovanović"}}
```

## Error codes

Every code in `src/` (all are `Rejection(status, code)`), with the text the page shows
(`ERR` in `static/js/text.js`).

| Code | Status | Meaning | Text on the page |
|---|---|---|---|
| `bad_race` | 400 | race is not `21`, `10` or `42` | Izaberi trku. |
| `bad_shirt` | 400 | shirt is not `S`, `M`, `L`, `XL` | Izaberi veličinu majice. |
| `bad_package` | 400 | package is not `regular`, `vip` or empty | Izaberi startni paket. |
| `bad_jmbg` | 400 | not 13 digits, wrong control digit or no such date | JMBG nije ispravan. |
| `bad_email` | 400 | malformed e-mail address | E-mail adresa nije ispravna. |
| `bad_username` | 400 | not 3-20 of `a-z 0-9 _` | Korisničko ime: 3–20 malih slova, cifara ili _. |
| `bad_password` | 400 | shorter than 8 or longer than 128 bytes | Lozinka mora imati najmanje 8 znakova. |
| `missing_num` | 400 | `num` missing or not a number | none: the generic "Nešto nije u redu. Pokušaj ponovo." |
| `no_session` | 401 | no cookie `s`, or the session ended | Prijavi se ponovo. |
| `not_verified` | 403 | the JMBG is not in the citizens database, or the name does not belong to it (one answer for both, so that it does not tell whether a JMBG exists) | Ime, prezime i JMBG se ne slažu sa bazom građana. |
| `cross_site` | 403 | a `POST` the browser marks as sent from another site (a fixed answer of `src/errors.rs`, not a `Rejection`) | none: the page's own requests are `same-origin` and never get it |
| `missing_code` | 403 | cancel without a cookie and without a code | none: the generic text |
| `bad_code` | 403 | no such number, or the code does not fit | Prijava nije pronađena ili kod nije ispravan. |
| `bad_login` | 403 | unknown user or wrong password (same answer) | Pogrešno korisničko ime ili lozinka. |
| `no_registration` | 404 | no such number, or not this account's | Prijava nije pronađena. |
| `closed` | 409 | the race closed 48 h before its start | Prijave za ovu trku su zatvorene. |
| `full` | 409 | no free place in the pool | Nema više slobodnih mesta. (for VIP: Nema više slobodnih VIP mesta.) |
| `day_taken` | 409 | this JMBG already runs that day | Već imaš prijavu za taj dan. |
| `cancel_closed` | 409 | cancelling closed 48 h before the start | Otkazivanje je moguće najkasnije 48 h pre starta. |
| `edit_closed` | 409 | editing closed 48 h before the start | Izmena je moguća najkasnije 48 h pre starta. |
| `username_taken` | 409 | username exists, in any letter case | Korisničko ime je zauzeto. |
| `jmbg_taken` | 409 | an account with this JMBG exists | Za ovaj JMBG već postoji nalog. |
| `storage` | 500 | the journal write failed (or no random bytes); nothing changed | Greška pri čuvanju. Pokušaj ponovo. |
| `accounts_full` | 503 | 10,000 accounts exist (`MAX_ACCOUNTS`) | Trenutno nije moguće otvoriti nalog. |

The page always sends `num`, and it cancels through `/api/mine/cancel` only registrations it holds
a cookie for, so it meets `missing_num` and `missing_code` only in a corner case (a cookie that
expired while the page was open); then the visitor sees the generic text.

## Journal records

`DATA/registrations.log`: one record per line, fields separated by TAB, then TAB and the CRC-32 of
the line as 8 hex digits, then LF. The authoritative description is the comment at the top of
`src/journal.rs`.

| Type | Fields after the letter | Written by |
|---|---|---|
| `H` | format version (1), journal id, `base_seq`, next start number of races 0, 1, 2 | `Journal::open` (new file), `Journal::rewrite` |
| `R` | seq, then `Registration::journal_fields`: num, race index, shirt, JMBG, first, last, e-mail, created, SHA-256 of the code (`-` for an account's), payment reference, VIP `1`/`0` | `App::add` |
| `C` | seq, start number, time of the cancellation | `App::cancel`, `App::cancel_for_account` |
| `E` | seq, old number, new number, race index, shirt | `App::edit` |
| `A` | seq, then `Account::journal_fields`: id, username, salt, rounds, hash, JMBG, first, last, e-mail, created | `App::create_account` |

An example `R` line from the demo (TABs shown as spaces):
`R 21 320 2 M 2412002715396 Mina Radović x@example.rs 1797955133 dcba57c8…be74 6FE52BBC 0 69d4c71a`.
