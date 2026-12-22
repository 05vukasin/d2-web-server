# The state line format (format 1)

This is the one description of how the server sends the public state: the races and the start
list. The encoder is `src/wire.rs`; the reference decoder is `decode_state` in `test/e2e.py`;
both are checked against the same test vectors, `test/state_vectors.txt`.

`GET /s` answers the whole state in this format. `GET /api/state` (JSON) stays as it is, as the
readable view and as the oracle the end-to-end test compares `/s` with; the page moves to `/s` in
a later task (#39).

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
| 2 | FINAL | the state will not change any more; stop asking (used from #42) |

`GET /s` always sends RESET, so its header is `11<version>`.

### Codes

| Bits | Meaning |
|---|---|
| 0 and 1 | the race: 0 = 21 km, 1 = 10 km, 2 = 42 km |
| 2 | a VIP place |

So 0, 1 and 2 are regular places and 4, 5 and 6 are VIP places; 3 and 7 are unused.

### Records

- `put` adds the entry with that start number, or replaces the entry with that number where it
  is. Applying it twice gives the same list.
- `remove` deletes the entry with that start number, if there is one. Also idempotent.

A full state contains only `put` records, in the order of the server's list. Lists of changes
(`GET /s/<N>`, #38) use both.

An empty body means "nothing new".

## Rules that keep the format safe and extensible

- **Names cannot break the framing.** The encoder writes every byte below 0x20 (tab, line feed,
  any control character) as a space. All bytes of a multi-byte UTF-8 letter are 0x80 or above,
  so "ć" passes unchanged. `<` and `&` are sent as they are; only the page escapes them if it
  embeds the state in its HTML.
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
HTTP/1.1 200 OK\r\nConnection: close\r\nCache-Control: max-age=5\r\nContent-Length: 64\r\n\r\n
110\n30,1807945200,120,5 40,1807977600,120,5 20,1808028000,120,5\n
```

| Part | Why |
|---|---|
| status line | required. The reason phrase `OK` is optional (RFC 9112 section 4); the response writer keeps it today. |
| `Connection: close` | the server closes every connection after one answer, and RFC 9112 section 9.6 says it MUST then say so |
| `Cache-Control: max-age=5` | a cache (a CDN or the browser) may answer for 5 seconds; this also merges the questions of several tabs of one browser. An answer up to 5 s old is safe: the next one brings the change. |
| `Content-Length` | tells a complete answer from a cut one |
| no `Content-Type` | RFC 9110 section 8.3 is a SHOULD. The page reads the body as text, and it always starts with `1`, so no browser sniffs it as HTML. |
| no `ETag` | a later task (#38) puts the version into the URL (`/s/<N>`), so a validator would only add bytes to every question |
| no `Date` | RFC 9110 section 6.6.1 says an origin with a clock MUST send it. We knowingly do not: a Date would change every second, and the answer is built once per version of the state. Caches use the time they received it. |

Every header today has a space after the colon, which RFC 9112 section 5 makes optional. Both the
space and the reason phrase are decided for all answers together (#99); the end-to-end test keeps
the head size in one named constant, `S_HEAD_BYTES`, so that change touches one line.

Sizes today, read off a raw socket (head + body, plain; the body after `gzip -9` in brackets).
"90 places" is every regular place taken, from the journal `scripts/harness.py` builds:

| State | `GET /s` | `GET /api/state` |
|---|---|---|
| empty | 84 + 64 = 148 B (body gzip 61) | 157 + 275 = 432 B (body gzip 151) |
| 90 places | 86 + 1,879 = 1,965 B (body gzip 806) | 158 + 2,631 = 2,789 B (body gzip 929) |

The head of `/s` would be 79 B (empty) and 81 B (full) without the reason phrase and the spaces
after the colons.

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
<name>` and `remove <num>` lines (each is one change, so the version is their count), optionally
`skew <seconds>`, and ends with `full <message>`: the exact body of `GET /s` for that state, with
a line feed written as `\n` (and a tab as `\t`, a backslash as `\\`). The cases: empty; three
registrations; a cancellation; an edit that keeps its place; a name with a tab; a name with `<`
and `&`; the longest name in `data/citizens.csv` (22 bytes); VIP places; the test clock.

- `vectors_match_the_encoder` in `src/wire.rs` encodes each case and compares byte for byte.
- "the Python decoder passes the shared vectors" in `test/e2e.py` decodes each message and
  compares the list, the races, the version and the skew.
- The page's decoder (#39) will read the same file.
