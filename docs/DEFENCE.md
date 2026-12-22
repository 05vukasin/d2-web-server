# The defence: demonstration script, questions, glossary

Part one is the order in which to show the work, following the assignment ([ASSIGNMENT.md](ASSIGNMENT.md)
names the step for every requirement). Part two is a list of likely questions with short answers.
Part three pairs the course's Serbian terms with the names in the code.

## Part one: the demonstration

Every command below was run, in this order, against a fresh server (on another port and folder);
the outputs are copied from that run. Codes, references and dates differ in every run; start
numbers are the same if the steps are followed exactly. The clicks in the browser (steps 3, 5,
6, 8, 11, 14 and 18) were not part of that run. Run the commands in **bash**
(type `bash` first if the terminal starts fish), from the repository folder. People come from
`data/citizens.csv`. Port 8080 is used so that a server on the default 7878 is not disturbed.

**1. Build.** `./scripts/dev.sh build`. *Say:* one Cargo package with an empty `[dependencies]`;
`build.rs` first joins the client's sources in `static/` into one page, then the compiler builds
the server, which embeds it. The executable is `./.bin/server`. *Can go wrong:* the build waits
for the machine-wide lock while another build runs; that is normal.

**2. Start the server** in terminal 1:

```
rm -rf /tmp/defence && mkdir /tmp/defence && cp data/citizens.csv /tmp/defence/
ADDR=127.0.0.1:8080 DATA=/tmp/defence ./.bin/server
```

It prints `Citizens: 120 from citizens.csv, 0 from citizens.bin. Journal <id>: version 0, 0
registrations, 0 accounts` and `Marathon server listening on http://127.0.0.1:8080`. In terminal 2:
`U=http://127.0.0.1:8080`. *Can go wrong:* "Address already in use" means another program holds
8080: pick another port in both places.

**3. Connect and read the greeting.** Open `http://127.0.0.1:8080` in a browser: the three coins
with free places, PRIJAVA, MOJE PRIJAVE. Then `curl -s -i $U/ | head -8` shows
`HTTP/1.1 200 ` (no reason phrase: RFC 9112 makes it optional, docs/HTTP.md), `Connection:close`,
`Content-Type:text/html; charset=utf-8` and `Content-Length:45372`. *Say:* HTTP is client-first, so the greeting is the answer to the first
request, and its options are on the page (ASSIGNMENT.md, O2).

**4. Free places.**

```
curl -s $U/api/state | python3 -c 'import json,sys; s=json.load(sys.stdin); [print(r["km"], "km:", r["capacity"]-r["taken"], "free of", r["capacity"]) for r in s["races"]]'
```

prints `21 km: 30 free of 30`, `10 km: 40 free of 40`, `42 km: 20 free of 20`. *Say:* the page
reads the same numbers from `GET /s` (the line format, docs/STATE-PROTOCOL.md) and then asks
`GET /s/<version>`: 7.5 to 22.5 s after loading, then less and less often while nothing changes (up
to every 5 minutes), at once when the visitor comes back, within 15 s when the page is touched, never from a hidden
tab (docs/STATE-PROTOCOL.md, "When the page asks"); an unchanged state answers `204` without a body.

**5. A registration and its text file.**

```
curl -s -i -c /tmp/ana.txt --data-urlencode "name=Ana Petrović" -d jmbg=0101990715557 -d email=ana@example.rs -d race=21 -d shirt=M $U/api/register; echo
curl -s -D - -b /tmp/ana.txt -o /tmp/potvrda-101.txt $U/api/mine/receipt/101
cat /tmp/potvrda-101.txt
```

`201 Created`, a `Set-Cookie: p101=...; HttpOnly; SameSite=Strict; Path=/api/mine`, then the
receipt with `Content-Disposition: attachment; filename="potvrda-101.txt"`: start number 101, Ana,
Petrović, JMBG, e-mail, `Polumaraton (21 km)`, `Start: 17.04.2027. 09:00`, shirt M, package
`običan`, the date of registration, `Startnina: plaća se (18-70 godina na dan trke)`, the payment
reference and the cancellation code. *Say:* the line went to the journal and to the disk before
this answer was sent (`App::commit`). Then do the same in the browser and press POTVRDA .TXT.

**6. Many clients at once.** Fill the marathon to 19 of 20, then send two registrations at the
same moment for the last place:

```
reg() { curl -s --data-urlencode "name=$2 $3" -d jmbg=$1 -d email=x@example.rs -d race=$4 -d shirt=M $U/api/register; echo; }
tail -n +4 data/citizens.csv | head -19 | while IFS=, read j f l; do reg $j $f $l 42 > /dev/null; done
IFS=, read j1 f1 l1 < <(sed -n 23p data/citizens.csv)
IFS=, read j2 f2 l2 < <(sed -n 24p data/citizens.csv)
reg $j1 $f1 $l1 42 > /tmp/a.txt & reg $j2 $f2 $l2 42 > /tmp/b.txt & wait
cut -c1-60 /tmp/a.txt /tmp/b.txt
```

One line starts `{"registration":{"num":320,...`, the other is `{"error":"full"}` (which one wins
varies). *Say:* the event loops take every connection at once and hand registrations to two helper
threads; the check for a free place and the write that takes it run under one write lock, so the last place goes to exactly one client. The
test "exactly 19 succeed and 11 are told it is full" does it with 30 threads. Also open the page
in two browser windows: a registration in one appears in the other within about 15 s while you
use it, or at once when you switch to it (it asks then if its last question is older than 5 s).

**7. A second registration on the same day** (Ana asks for the 10 km, also on Saturday):
`curl -s -i --data-urlencode "name=Ana Petrović" -d jmbg=0101990715557 -d email=ana@example.rs -d race=10 -d shirt=M $U/api/register`
→ `HTTP/1.1 409 ` and `{"error":"day_taken"}`.

**8. Wrong input.** Change one thing at a time in step 7's command, with `race=42`:
`jmbg=0101990715558` (wrong control digit) → `{"error":"bad_jmbg"}`; `email=ana@example` →
`{"error":"bad_email"}`; `name=Ana Marković` → `{"error":"not_verified"}`; `jmbg=0101990715565`
(valid, but nobody in the database) → the same `{"error":"not_verified"}`, byte for byte, so the
answer never tells whether a JMBG exists. In the page the same mistakes
mark the field red before anything is sent. *Say:* the page's check only saves a round trip; the
server decides.

**9. Kill the server and start it again.**

```
kill -9 $(ss -ltnpH 'sport = :8080' | grep -o 'pid=[0-9]*' | cut -d= -f2)
curl -s $U/api/state; echo "curl exit $?"
tail -c 300 /tmp/defence/registrations.log
```

`curl exit 7`: nothing listens. The journal ends with `R` lines (TAB-separated, the last field the
CRC-32). Start the server again with step 2's second line: it prints `version 21, 21
registrations`, and `GET /api/state` shows the same list. *Say:* `kill -9` gives the program no
chance to save anything, and nothing is lost, because every acknowledged change was already synced
(`fdatasync`). *Can go wrong:* `kill` without a pid means the server was not on 8080.

**10. The 48 hours, with a moved clock.** Stop the server (Ctrl+C) and start it with
`FAKE_NOW=2027-04-15T09:00 ADDR=127.0.0.1:8080 DATA=/tmp/defence ./.bin/server`. It warns
`WARNING: FAKE_NOW is set, the clock is shifted by ... seconds (testing only)`. Then:

```
curl -s --data-urlencode "name=Nikola Ilić" -d jmbg=2311979710405 -d email=x@example.rs -d race=21 -d shirt=M $U/api/register; echo
curl -s -d jmbg=0101990715557 -d email=ana@example.rs $U/api/lookup; echo
curl -s -b /tmp/ana.txt -d num=101 $U/api/mine/cancel; echo
```

→ `{"error":"closed"}`, Ana's 101 with `"status":"locked"`, `{"error":"cancel_closed"}`. Restart
with `FAKE_NOW=2027-04-17T09:01` and repeat the lookup: `"status":"finished"`. Restart without
`FAKE_NOW` before going on. *Say:* the half marathon starts 17.04. at 09:00 Belgrade summer time,
so it closes exactly at 15.04. 09:00; the clock is in Unix seconds, so 48 hours are real hours.

**11. My registrations by JMBG and e-mail.**
`curl -s -d jmbg=0101990715557 -d email=ana@example.rs $U/api/lookup` → `[{"num":101,...,
"status":"open"}]`; with `email=ana@other.rs` → `[]`. In the page: MOJE PRIJAVE, PRONAĐI; the tag
reads U OBRADI.

**12. Sign up, log in, register with race and shirt only.**

```
curl -s -i -c /tmp/marko.txt -d username=marko -d password=lozinka123 --data-urlencode "name=Marko Jovanović" -d jmbg=1206985714747 -d email=marko@example.rs $U/api/account/register; echo
curl -s -c /tmp/marko.txt -d username=marko -d password=lozinka123 $U/api/account/login; echo
curl -s -d username=marko -d password=pogresna1 $U/api/account/login; echo
curl -s -b /tmp/marko.txt -d race=21 -d shirt=L $U/api/account/reg; echo
```

→ `201` with `Set-Cookie: s=...; HttpOnly; SameSite=Strict; Path=/api/account; Max-Age=604800`;
`{"account":{"username":"marko","name":"Marko Jovanović"}}`; `{"error":"bad_login"}`; a
registration with number 102. *Say:* the password is stored only as a salted PBKDF2 hash; a log-in
takes about half a second on purpose. `curl -s -b /tmp/marko.txt $U/api/account/me` lists it.

**13. A taken username and a taken JMBG.**

```
curl -s -d username=MARKO -d password=lozinka123 --data-urlencode "name=Jelena Nikolić" -d jmbg=0803993717377 -d email=jelena@example.rs $U/api/account/register; echo
curl -s -d username=marko2 -d password=lozinka123 --data-urlencode "name=Marko Jovanović" -d jmbg=1206985714747 -d email=marko@example.rs $U/api/account/register; echo
```

→ `{"error":"username_taken"}` (letter case does not matter), `{"error":"jmbg_taken"}`.

**14. VIP until full.** Six people sign up and each asks for a VIP place in the marathon, whose 20
regular places are already full:

```
acct() { curl -s -c /tmp/$1.txt -d username=$1 -d password=lozinka123 --data-urlencode "name=$3 $4" -d jmbg=$2 -d email=$1@example.rs $U/api/account/register > /dev/null
         curl -s -b /tmp/$1.txt -d race=42 -d shirt=M -d package=vip $U/api/account/reg | head -c 80; echo; }
sed -n 30,35p data/citizens.csv | while IFS=, read j f l; do acct ${f,,} $j $f $l; done
```

Five lines `{"registration":{"num":321,...` to `325`, then `{"error":"full"}`. `GET /api/state` now
lists those five with a fourth element `1` (`[321,"Anja Milenković",2,1]`), while the marathon's
`taken` stays 20. *Say:* 5 VIP places per race on top of the regular ones, two separate pools. In
the page the coin's ring ends with 5 yellow places and VIP runners have a yellow frame.

**15. Edit.** Marko moves his 102 to the 10 km with shirt XL, then tries the full marathon:

```
curl -s -b /tmp/marko.txt -d num=102 -d race=10 -d shirt=XL $U/api/account/reg/edit | head -c 200; echo
curl -s -b /tmp/marko.txt -d num=201 -d race=42 -d shirt=XL $U/api/account/reg/edit; echo
```

→ a registration with `"num":201,"race":"10","shirt":"XL"` and the same `ref`; then
`{"error":"full"}`, and 201 stays as it was. *Say:* an edit obeys the rules of a new registration;
the old place is freed only by the record that takes the new one.

**16. Cancel.** `curl -s -b /tmp/marko.txt -d num=101 $U/api/account/reg/cancel` →
`{"error":"no_registration"}` (101 is Ana's; another person's number looks like a missing one);
with `num=201` → `{"ok":true}`, and the 10 km's `taken` in `/api/state` drops back.

**17. Restart: sessions end, accounts stay.** Ctrl+C, start again (step 2), then
`curl -s -b /tmp/marko.txt $U/api/account/me` → `{"error":"no_session"}`; log in again (step 12's
second line) and `me` works. At this start the server printed `journal: rewritten, 3 records
removed` (the edit, the cancellation and the registration it removed are folded away) and
`... 26 registrations, 7 accounts`.

**18. The same in the page.** Under MOJE PRIJAVE: NOVI NALOG, sign up as another person from
`data/citizens.csv`; NOVA PRIJAVA asks only race, shirt and OBIČAN/VIP; under each registration
small icons: QR code, the receipt, change (pencil), cancel (cross, press twice). The icon next to
the name logs out.

**Optional: the wire.** `curl -v` shows the request and response lines; [CAPTURE.md](CAPTURE.md)
shows the handshake, the request, the answer and the two `FIN` in Wireshark.

## Part two: likely questions

1. **Why HTTP over TCP and not an own protocol?** TCP gives a reliable, ordered byte stream, which
   a registration needs: a lost or duplicated request would be a lost or double registration.
   HTTP on top gives the framing (where a request ends: `Content-Length`), status codes and a free
   client, the browser. The parser is still written by hand (`src/request.rs`), so nothing is hidden.
2. **Why not UDP?** UDP has no connection, no retransmission and no order; we would have to rebuild
   all of it to make a registration arrive exactly once. Browsers cannot speak raw UDP. UDP suits
   data where a late packet is useless (voice, DNS), not a form.
3. **What happens on the wire during one registration?** Three-way handshake (`SYN`, `SYN-ACK`,
   `ACK`), the request in one segment and its acknowledgement, the `201` answer after the journal is
   synced, then the server's `FIN` and the client's `FIN`. About ten packets in all. The gap between
   request and answer is mostly the `fdatasync`.
4. **Why no keep-alive?** An open idle connection would sit in the table doing nothing between
   questions that come 15 s to 5 minutes apart, holding a descriptor and a place of `MAX_CONNS`.
   Closing after each answer keeps one request and one state machine per connection. The cost is a
   new handshake per request, which is small next to a page view.
5. **Thread pool, a thread per client, or an event loop?** A thread per client lets a flood of
   connections create unbounded threads and memory. A pool of threads made once (this server had
   16 until #32) bounds them, but each thread waits inside `read` on one client, so 16 clients that
   say nothing stop everybody else. An event loop (`src/event_loop.rs`) waits in `epoll_wait` on all
   sockets at once and is woken only for those with something to do: a silent connection costs a
   table slot (88 B) and a descriptor, not a thread. One loop per core, plus two helper threads for
   the work that must wait for the disk or a password hash. Measured side by side before the pool
   was removed: the loops were at least as fast, with 6 system calls per request instead of 10 and
   half the memory (docs/EVENT_LOOP.md, "Before and after").
6. **How do two clients not take the same last place?** `App::add` takes the state's write lock,
   checks for a free place and the day rule, writes the journal and updates memory, all before
   unlocking. A second client waits on the lock and then sees the place taken. The e2e test races
   30 threads for 19 places and gets exactly 19 successes.
7. **What does fsync guarantee?** `sync_data` returns only when the line is on the disk, so a power
   cut afterwards cannot lose it. We send the answer only after that, so every `201` the client saw
   is durable. A crash in the middle leaves at most one unfinished last line, cut off at start.
   Where that stops (a drive that lies about flushes), what it costs (1.5 ms per synced write on the laptop, measured) and the power-cut test: [DURABILITY.md](DURABILITY.md).
8. **What if the disk is full?** The write fails, the file is cut back to its previous length, the
   state in memory does not change and the client gets `500 storage`. The next attempt fails the
   same way, cleanly. Tested in `test/durability.py` ("full disk: ...").
9. **Why is the password not stored, and what is the salt?** Whoever reads the journal must not
   learn passwords, so we store PBKDF2-HMAC-SHA256 with 600,000 rounds. The salt (16 random bytes
   per account) makes equal passwords hash differently, so precomputed tables do not work. Log-in
   recomputes the hash and compares in constant time.
10. **What do HttpOnly and SameSite do?** `HttpOnly` hides the cookie from JavaScript, so an
    injected script cannot steal the session. `SameSite=Strict` stops the browser from sending it
    with requests started by another site, which blocks cross-site request forgery. `Path` limits
    where it travels at all.
11. **How are the 48 hours computed across the change to summer time?** All times are Unix seconds;
    a race's start is converted once from Belgrade time with the right offset (`date::offset`).
    "Open" means `now < start - 172,800` seconds, which is 48 real hours whatever the clocks do.
    In 2027 summer time begins 28 March, outside the window anyway.
12. **How does the JMBG control digit work?** Weights 7,6,5,4,3,2,7,6,5,4,3,2 multiply the first 12
    digits; `K = 11 - sum mod 11`, and 10 or 11 become 0. The first seven digits must also be a
    real date. See `jmbg::control_digit` and `jmbg::birth_date`.
13. **How is the age for the fee computed?** From the JMBG's date of birth to the race's day, in
    full years (`jmbg::age_on`). 18 to 70 inclusive pay. VIP does not change the fee.
14. **Why is the client a separate project, and is it?** Its sources are `static/` with their own
    build step, and it reaches the server only through HTTP. It is in the same repository and is
    served by the server; whether that counts as two projects has not yet been asked of the staff.
15. **How does the server notice a lost or damaged journal line?** Each line ends with a CRC-32
    and carries a sequence number one higher than the previous. A bad line in the middle stops the
    start (exit 3) instead of guessing; only a torn last line is cut off. A person then runs
    `d2-web-server salvage` once: it keeps every intact record, keeps the damaged file as
    `registrations.log.damaged`, and names the lost lines by number and offset, never by content.
16. **What protects against two servers on one data folder?** `Journal::open` takes an exclusive
    `flock` on the folder; the second server stops with "another server is already using". The
    kernel drops the lock when the process dies, even by `kill -9`.
17. **What does a slow or malicious client cost?** One slot of the connection table for at most 6
    seconds: the whole request must arrive within `DEADLINE_SECS` (5 s, closed between 5 and 6 s), and
    when the table is full the oldest connection that has not sent a request is closed first. Heads over 4 KB and bodies over 2 KB are refused
    before they are read. A panic while handling a request loses only that connection.
18. **How does the page learn about other people's registrations?** It asks `GET /s/<version>`,
    "anything new since this version?"; an unchanged state answers `204` with no body. It asks 15 s
    after a change, twice as long after every answer with nothing new (up to 5 minutes), at once
    when the visitor comes back, and never from a hidden tab (docs/STATE-PROTOCOL.md). The server
    builds every answer once per change, not per request.
19. **Where are JMBG and e-mail visible?** Only in the journal (mode 0600), in the owner's answers
    and on the receipt. The public state has number, name and race only; no log line holds them.
20. **What was written by hand instead of a library?** The HTTP parser, the epoll event loop (with hand-written system calls), SHA-256,
    HMAC, PBKDF2, CRC-32, the calendar and Belgrade time, the journal, the QR encoder and the
    citizens file format. `Cargo.toml` has no dependencies.
21. **What happens to sessions on restart?** They live only in memory, so everyone is logged out;
    accounts are in the journal, so users simply log in again. That is intended (`src/sessions.rs`):
    no session token or its hash ever reaches the disk.
22. **What does the start number say?** The race: 101-199 half marathon, 201-299 10 km, 301-399
    marathon. Numbers are not reused while their registration is alive.

## Part three: glossary

| Serbian (course) | English | In the code |
|---|---|---|
| klijent, server | client, server | `static/`, `src/` |
| utičnica (soket) | socket | `TcpListener`, `TcpStream` |
| port, adresa | port, address | `ADDR` |
| aplikativni / transportni / mrežni sloj | application / transport / network layer | HTTP / TCP / IP |
| sloj veze podataka | data link layer | Ethernet (`d2tap0` in CAPTURE.md) |
| uspostavljanje veze (trostruko rukovanje) | three-way handshake | `accept` |
| raskidanje veze | connection close (`FIN`) | a connection removed from the loop's table (`Conns::remove`) |
| pouzdan / nepouzdan prenos | reliable / unreliable transfer | TCP / UDP |
| zahtev, odgovor | request, response | `Request`, `Response` |
| zaglavlje, telo poruke | header, body | `request::parse`, `prepared::header` |
| statusni kod | status code | `Rejection(409, ...)` |
| nit | thread: the event loops and two helper threads | `src/event_loop.rs`, `src/helpers.rs` |
| istovremeni pristup, zaključavanje | concurrency, locking | `RwLock`, `Mutex` |
| perzistentnost | persistence | `src/journal.rs` |
| kolačić, sesija | cookie, session | `p<num>`, `s`, `src/sessions.rs` |
| heš, so | hash, salt | `crypto::sha256`, `Account::salt` |
| prijava (na trku) | registration | `Registration`, `/api/register` |
| prijavljivanje (na sistem), registracija korisnika | log-in, sign-up | `/api/account/login`, `/api/account/register` |
| startni broj, startnina, startni paket | start number, entry fee, start package | `num`, `pays_fee`, `vip` |
| izmena, otkazivanje | edit, cancellation | `App::edit`, `App::cancel` |
| u obradi, zaključana, završena | open, locked, finished | `Registration::status` |
| baza građana, JMBG, kontrolna cifra | citizens database, personal number, control digit | `src/citizens.rs`, `src/jmbg.rs` |
