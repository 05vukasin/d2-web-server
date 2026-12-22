# The page carries the state: one request for a first visit

Issue #71. Before it, a first visit was two requests, each on its own TCP connection (the
server answers one request per connection): `GET /` for the page, then `GET /s` for the state.
Now the page arrives with the current state inside it, so the visitor sees the list as soon as
the page is there, one round trip earlier.

| first visit, every place taken | requests | bytes on the wire (headers and bodies) |
|---|---|---|
| before (#71) | 2: `GET /` and `GET /s` | 19,805 |
| after | 1: `GET /` | 19,820 |
| with the state compressed (#72, below) | 1: `GET /` | 18,902 |

The numbers come from `./scripts/dev.sh size` (`test/size.py`), which reads the answers over a raw
socket, so they count exactly what a client receives.

## Where the state goes in the page

`static/index.html` has one empty slot right after the charset declaration:

```html
<!doctype html>
<html lang="sr">
<head>
<meta charset="utf-8">
<script id="s0" type="text/plain">STATE</script>
<meta name="viewport" ...>          (the rest of the page, unchanged)
```

A `<script>` whose type is not a script type is a *data block*: the browser does not run it, and
the page reads it with `$('s0').textContent` (`ask` in `static/js/state.js`). It comes before the
page's own script, so the state is there when that script starts.

STATE is exactly the body of `GET /s` of the same version (the line format,
docs/STATE-PROTOCOL.md), never escaped. Inside a script element the HTML parser reads raw text up to
the first `</script`, turns CR into LF and NUL into U+FFFD. So the server refuses to embed a state
that contains `<`, NUL or CR, is not UTF-8, or is longer than 60,000 B, and leaves the slot empty
instead (`embeddable` in `src/assets.rs`); the page then asks `GET /s` as before. The line format
already writes every byte below 0x20 as a space, so in practice only a `<` in a name empties the
slot. It is one pass over the bytes, and there is no escaping code to get wrong.

## A gzip stream, piece by piece

Browsers get the page compressed with gzip (#69). Compressing 48 KB again at every registration
would cost CPU at exactly the moment the server is busiest. It is not needed, because of how a
gzip stream is built (RFC 1952, with the deflate format of RFC 1951 inside):

```
10 B      header       1f 8b | 08 | 00 | 00 00 00 00 | 02 | ff
                       magic   deflate  no flags  no time stamp  XFL  OS (unknown)
...       deflate data a chain of blocks
4 B       CRC-32 of the uncompressed content, little endian
4 B       length of the uncompressed content mod 2^32, little endian
```

**Deflate data is a chain of blocks.** Each block starts with a 3-bit header: BFINAL (1 = this is
the last block) and BTYPE (00 stored, 01 fixed Huffman codes, 10 dynamic Huffman codes). A decoder
reads blocks until it has finished one marked final. Blocks are independent in their coding: each
compressed block carries (or implies) its own Huffman codes. The only thing that crosses a block
boundary is the *window*: a compressed block may say "copy 20 bytes from 3,000 bytes back", and
"back" may reach into earlier blocks, up to 32 KB.

**A stored block is uncompressed.** After its 3 header bits it skips to the next byte boundary,
then holds LEN (2 bytes, little endian), NLEN (LEN with every bit inverted, a check) and LEN raw
bytes. LEN has 16 bits, so one block holds at most 65,535 B (`stored_blocks` in
`src/assets/gzip.rs` writes several when needed). The header byte of a stored block that is not
the last one is `00`: BFINAL 0, BTYPE 00, five bits of padding.

So the page is cut in two at the slot, right after `<script id="s0" type="text/plain">`:

- HEAD: everything before the cut (97 B: doctype, `<html>`, `<head>`, charset, the slot's opening tag);
- TAIL: everything after it, starting with `</script>`.

`build.rs` compresses TAIL once, with `gzip -9 -n`, and keeps only the deflate data between the
10-byte header and the 8-byte trailer (`page_tail.deflate`). Each time the state changes, the
server writes (`gzip::member`):

```
size   content
10     1f 8b 08 00 00 00 00 00 02 ff      the gzip header
C      HEAD, then STATE, as one block     fixed Huffman code, not final (#72, below),
       with the fixed Huffman code        then an empty stored block: 3 bits, padding, 00 00 ff ff
D      TAIL_DEFLATE                       made at build time; its last block is marked final
4      CRC-32 of HEAD + STATE + TAIL
4      len(HEAD + STATE + TAIL), little endian
```

Until #72 the C bytes were one stored block (`00`, LEN, NLEN, then HEAD and STATE as they are,
`stored_blocks`); `member` still writes that form when it is not longer than the fixed block,
which for the real page never happens. This is one valid gzip member, for three reasons:

1. **The seam is on a byte boundary.** The gzip header is 10 whole bytes and the first part ends
   on a byte boundary (a stored block by construction, the fixed block because an empty stored
   block follows it, below), so the first block of TAIL_DEFLATE starts at bit 0 of a
   byte, exactly where it started when `gzip` wrote it after its own header. No bit has to be
   shifted.
2. **The first half ends correctly.** The first part is marked *not* final, so the decoder goes
   on to the next block. The last block of TAIL_DEFLATE *is* marked final, as `gzip` left it, and
   its last byte carries the padding to the byte boundary before the trailer.
3. **TAIL_DEFLATE never looks back past its own start.** It was compressed on its own, so none of
   its back-references reaches before its first byte. That HEAD and STATE now stand in front of
   it in the window does not matter: nothing points at them.

A complete toy example, a unit test in `src/assets/gzip.rs` (`toy_member`): HEAD + STATE = `AB`,
TAIL = `C` (whose deflate data is `73 06 00`), 28 bytes in all, accepted by Python's `gzip` and
`zlib` and by `gzip -t`:

```
1f 8b 08 00 00 00 00 00 02 ff | 00 02 00 fd ff 41 42 | 73 06 00 | 48 03 83 a3 | 03 00 00 00
header                        | stored "AB"          | "C" final| CRC "ABC"   | length 3
```

The same member with "AB" as a fixed block (`toy_member_fixed`), 29 bytes:

```
1f 8b 08 00 00 00 00 00 02 ff | 72 74 02 00 00 00 ff ff      | 73 06 00 | 48 03 83 a3 | 03 00 00 00
header                        | fixed "AB", empty stored blk | "C" final| CRC "ABC"   | length 3
```

For two bytes the stored form is one byte shorter, so `member` writes the first one.

One gzip member and never two: gzip allows several members one after the other, but Chromium
reads only the first and drops every byte after its trailer (`STATE_IGNORING_EXTRA_BYTES` in
`net/filter/gzip_source_stream.cc`). Chromium does not check the CRC-32 either, but curl, Python and
caching proxies do, so it has to be right.

## The checksum of the whole

The trailer holds the CRC-32 of the whole plain page, HEAD + STATE + TAIL, about 48 KB. There are
two ways to get it.

**What the server does: compute it over the whole plain page.** `crc32::checksum` (the
bit-by-bit CRC-32 the journal already uses) runs over the plain page once per change. The plain
page has to be written into memory anyway (it is the answer for clients without gzip), and it is
hashed once more with SHA-256 for the entity tag. So the work per change is a fixed, small number
of passes over about 48 KB, a few hundred times in the life of the site.

**What it could do: combine the CRCs of the parts.** CRC-32 is linear over GF(2): every step
(shift right, xor in the polynomial when the bit that falls out is 1, xor in the next data byte)
is an xor of bits. The 32-bit register after reading TAIL is therefore `M · r ⊕ c`, where `r` is
the register before TAIL, `c` is what TAIL alone contributes, and `M` is a fixed 32 × 32 bit
matrix that depends only on the *length* of TAIL. With `M` and `c` computed once (32 columns, one
per bit of `r`), the CRC of the whole needs a pass over HEAD + STATE only, then 32 conditional
xors. That is what zlib's `crc32_combine` does, with matrix squaring to get `M` for any length.
It is not done here because it saves nothing that matters: the 48 KB are copied for the plain
answer and hashed for the tag in the same change, and the matrix code would be the hardest part of
the file to explain. If the plain page ever stops being built per change, this is the step to add.

## Work per change, counted

Per change of the state (`page_with` in `src/assets.rs`, called from `prepare` in
`src/store.rs`), with P = 47,785 B the plain page with an empty slot, S the state, H = 97 B
the head up to the slot, D = 17,624 B the deflated tail:

| step | bytes |
|---|---|
| plain page assembled (HEAD, STATE, TAIL copied) | P + S |
| SHA-256 over it, for the ETag | P + S |
| CRC-32 over it, for the trailer | P + S |
| HEAD + STATE compressed into the fixed block (#72): every position hashed into the chain, candidates compared byte by byte | H + S read; counts below |
| gzip body assembled (the C bytes of that block, TAIL_DEFLATE copied) | C + D + 18 |
| both bodies copied once more behind their headers (`Wire::build`) | P + S + C + D + 18 |

At full state (S = 1,879 B, C = 1,063 B) that is 99,328 B hashed (2 × 49,664) and 136,738 B copied
(2 × (49,664 + 18,705)); at empty state (S = 64 B, C = 134 B) 95,698 B hashed and 131,250 B
copied. The encoder of #72 on H + S = 1,976 B at full state computes 2,771 three-byte hashes
(1,976 into the chain, 795 to look up), follows 720 chain links and compares 3,595 bytes; it
writes 591 literals and 206 back-references covering 1,385 B. At empty state (161 B): 276 hashes,
23 links, 99 bytes compared. It allocates its hash table (4,096 × 4 B) and one 4-byte link per
input byte for the call and frees them after. Nothing compresses the 47 KB tail again. Nothing of this happens per request: a request for the page copies a pointer to
the prepared answer, and allocates nothing (`alloc_page_200`, `alloc_page_304` in
`src/alloc_count.rs`).

Memory: each published set of prepared answers now holds its own page, plain and gzip, 49,664 + 18,705 B
at full state (19,623 B before #72), 47,849 + 17,776 B at empty state (before #71 all sets shared one static page). A set lives until the last
thread that served from it moves on to the next one. `./scripts/dev.sh footprint check` measures
`proc.rss_anon` at 360 kB after 1,024 requests, 292 kB before #71. The plain page repeats TAIL,
which is already in the executable; sending the answer as several pieces (the head, the state, the
static tail) would save those 47 KB per set, but needs a write of several buffers at once in the
event loop, which is outside this change.

## Revalidation

The entity tag is `W/"` + the first 8 hex digits of the SHA-256 of the plain page + `"`, the same
for both codings. It now changes with the state as well as with the build. A browser keeps the page
with `max-age=0` and asks again with `If-None-Match` on every visit:

- nothing changed since its copy: `304`, 113 B, as before;
- the state changed: the whole new page (gzip, 18,902 B with headers at full state), where before #71 it got
  the 113-byte 304 and then asked `GET /s` (or `/s/<N>`) for the state.

So a returning visitor after a change pays the page again instead of the state; one who comes
back with nothing changed pays the same as before. With a few hundred changes in the life of the
site, most revalidations between changes still get the 304.

Once the state is final (docs/STATE-PROTOCOL.md, "The final state") the page carries the state
with the FINAL flag and `Cache-Control: max-age=86400` instead of `max-age=0, s-maxage=1`: any
cache may hand it out for a day, and a page loaded from it never asks anything. A revalidation
then gets a 304 of 105 B (8 B shorter than before: the value is shorter).

## The page side

`ask` in `static/js/state.js` takes its first answer from the slot when it has text, otherwise
from `GET /s` (#39); after that it asks only "anything new since N?". The first question is
planned BASE (15 s, jittered) after the load (#40). `hasMine` is true only after this device has
registered (localStorage `mine` = `1`, or a registration in this tab), so a device that never
registered never asks `/api/mine`: a first visit is exactly one request.

## The state, compressed (#72)

As a stored block the state is sent as it is: 1,981 B for HEAD + STATE at full state (1,976 B of
text and 5 B of block header), about a tenth of the gzip page. A deflate block with the *fixed*
Huffman code compresses it without building or sending a code table, and without touching the
tail. `deflate::fixed_block` in `src/assets/deflate.rs` (about 130 lines, nothing but `std`) does
that, once per change.

**Two ideas.** Deflate replaces a string that occurred before by "copy L bytes from D bytes back"
(LZ77), and gives frequent symbols short codes (Huffman). This encoder does the first with a
small hash table, and takes the second ready-made from RFC 1951, which defines one fixed code.

### The fixed Huffman code (RFC 1951 section 3.2.6)

A block of type 01 codes everything with two alphabets known in advance. The literal/length
alphabet has 288 symbols: 0 to 255 are the bytes themselves, 256 is "end of block", 257 to 285 are
lengths. Its codes are:

| symbols | code bits | first code | what they are |
|---|---|---|---|
| 0 to 143 | 8 | `0011 0000` | bytes 0x00 to 0x8f: digits, letters, `\n`, `,`, every ASCII character |
| 144 to 255 | 9 | `1 1001 0000` | bytes 0x90 to 0xff: every byte of a UTF-8 letter, so `ć` (c4 87) costs 18 bits |
| 256 to 279 | 7 | `000 0000` | end of block (256), lengths 3 to 114 |
| 280 to 287 | 8 | `1100 0000` | lengths 115 to 258 |

Within a row the codes count up: `a` (0x61 = 97) is `0011 0000` + 97 = `1001 0001`. The four rows
together are a valid prefix code (no code is the start of another), so a decoder needs no table
from the stream. The distance alphabet is 30 symbols of 5 plain bits each.

Bit order: deflate fills each byte from its least significant bit (`BitWriter::bits`). A Huffman
code is written with its most significant bit first, so `BitWriter::code` reverses it before
handing it to `bits`; every other field (the block header, extra bits) goes in as a number, low
bit first. Example, the whole block for `a` (`4a 04 00 | 00 00 ff ff`):

```
bits in the order written       meaning
0                               BFINAL = 0: not the last block
1 0                             BTYPE = 01, low bit first: fixed Huffman code
1 0 0 1 0 0 0 1                 literal 'a', code 1001 0001, high bit first
0 0 0 0 0 0 0                   end of block, code 000 0000
0 0 0                           an empty stored block: BFINAL 0, BTYPE 00 ...
0 0 0 0 0                       ... padding to the byte boundary
                                then 00 00 ff ff: LEN 0, NLEN ffff
```

Grouped by 8 from the first byte's bit 0: `0101 0010` read backwards is `0100 1010` = 0x4a, and so on.

### A back-reference

A match of length L at distance D is two symbols, each with extra bits (RFC 1951 section 3.2.5,
the four tables at the top of `deflate.rs`):

- the length symbol 257 + k, where k is the last row of `LENGTH_BASE` not above L, then
  `L - LENGTH_BASE[k]` in `LENGTH_EXTRA[k]` bits;
- the distance symbol k (5 bits, high first), where k is the last row of `DISTANCE_BASE` not
  above D, then `D - DISTANCE_BASE[k]` in `DISTANCE_EXTRA[k]` bits.

Example from the full state: the line `1020Marko Jovanović` follows `1010Ana Petrović`, and
`1030Jelena Nikolić` comes next. When the encoder reaches the `ović` of `Jovanović` it finds
`ović\n10` (8 bytes, `ć` is two) 21 bytes back, in `Petrović\n1020`, and writes length 8 (symbol
262, code 7 bits, no extra bits) and distance 21 (symbol 8, 5 bits, then 21 - 17 = 4 in 3 extra
bits): 15 bits instead of 8 literals, 8 + 8 + 8 + 9 + 9 + 8 + 8 + 8 = 66 bits.

A match may overlap the bytes it produces: `aaaaaaaaaa` is one literal `a`, then length 9 at
distance 1. The decoder copies byte by byte, so each copied `a` is there before it is needed;
the encoder compares against the input, where those bytes already are, so it needs no special case.

How matches are found (greedy, the algorithm of the issue): a table `head` of 4,096 entries holds
the newest position whose next three bytes hash to each value, and `prev` links each position to
the previous one with the same hash. At each position the encoder follows at most 8 links,
newest first, never farther than 32,768 B back (the window deflate allows), counts the equal bytes
of each candidate (up to 258) and takes the longest; a tie goes to the nearer one, found first.
A match of 3 bytes more than 4,096 B back is written as literals, because its distance alone
would take 5 + 11 or more bits. Otherwise a match of at least 3 is written, or else one literal,
and every position covered goes into the chain. Positions closer than 3 bytes to the end have
no three bytes to hash and are never in the chain.

### Joining the stream at a byte boundary

TAIL_DEFLATE starts at bit 0 of a byte. A fixed block ends anywhere inside a byte, after its
end-of-block code, and the bits of the next block would start right there. So the encoder writes
one more block, an empty stored block: 3 header bits `000` (not final, stored), padding to the byte
boundary (a stored block always skips there), then LEN = `00 00` and NLEN = `ff ff`, and no data.
That costs 4 B and 3 bits, and the output ends exactly on a byte boundary with nothing final, as
the stored block of #71 did. (zlib's "sync flush" writes the same 4 bytes for the same reason.)
In `build.rs` the fallback writes the tail as one block marked final instead, padded with zero
bits, after which the gzip trailer follows.

### What it saves and what it leaves out

Measured with `./scripts/dev.sh size` (gzip body of `GET /`; headers 197 B unchanged):

| state | before (stored) | after (fixed block) | saved |
|---|---|---|---|
| full, 90 places | 19,623 B | 18,705 B | 918 B |
| empty | 17,808 B | 17,776 B | 32 B |

The first visit at full state is 18,902 B with headers, 4,422 B over the first flight of 14,480 B
(5,340 B before). The block for HEAD + STATE is 1,063 B instead of 1,981 B.

What it does not do, measured with Python's zlib on the same 1,976 B, each ending with the same
empty stored block (`Z_SYNC_FLUSH`):

| encoder of HEAD + STATE | bytes |
|---|---|
| stored (#71) | 1,981 |
| this encoder: fixed code, greedy, 8 links | 1,063 |
| zlib level 9, fixed code only (lazy matching, long chains) | 1,049 |
| zlib level 9, dynamic Huffman code | 873 |

So better matching (lazy or optimal parsing) would add 14 B, and a dynamic Huffman code (a code
fitted to the data and sent in the block header, which needs code-length counting, a length-
limited tree and the code-length alphabet: roughly three times the code) about 190 B. Compressing
the whole full page again with `gzip -9` per change gives 18,524 B, 181 B less than this, at the
price of running a compressor over 49 KB at every change.

The cost: the encoder is code that every installation carries. `exe.file` went from 740,296 B to
745,960 B (+5,664 B, `./scripts/dev.sh footprint`; the loaded part +5,668 B), which is paid once, on disk and when the
program is loaded, never per request. At 918 B saved per first visit at full state, the bytes
transferred are even after 7 first visits (5,664 / 918 = 6.2); with a nearly empty state (32 B saved)
after 178. A
larger executable costs nothing per request: a request for the page still copies a pointer to the
prepared answer.

When `gzip` is missing at build time (or `PAGE_GZIP=off`), `build.rs` compresses the tail with
the same encoder, as one final block: the page at empty state is then 21,472 B instead of 17,776 B,
but every build has a gzip variant.

## How it is checked

- `src/assets/deflate.rs`: the five vectors of the issue byte for byte (`fixed_block_vectors`),
  the bit order (`bit_writer_orders`), ten `a` as one overlapping match
  (`long_run_uses_overlapping_match`), the edges of the length and distance tables, a final block.
- `src/assets/gzip.rs`: the bytes of a stored block, the split of a long input, the toy member in
  both forms, and that `member` takes the shorter one.
- `src/assets.rs`: the page is HEAD + state + TAIL; the gzip body is the header, the fixed block
  of HEAD + state, TAIL_DEFLATE, CRC and length, for a state made of every character the slot
  accepts; a state with `<`, NUL, CR, invalid UTF-8 or over 60,000 B leaves the slot empty; the
  entity tag follows the state.
- `src/assets.rs`, `generated_members_decode_in_independent_decoders`: 3,029 inputs written as
  gzip members and decoded by `test/deflate_check.py` with Python's `zlib` (which must end exactly
  at the end of each member) and `gzip` modules, then all of them in one stream by the system's
  `gzip -t` and `zcat`, each compared byte for byte with what went in. The inputs: the empty
  state, every character the slot accepts, every byte value once (nothing repeats), random bytes,
  runs and repeats around the length limits (1 to 1,000), 70,000 equal bytes, 50 KB of text, a
  repeat 40,000 B back (out of the window) and 20,000 B back (in it), 3,000 states from a seeded
  generator (xorshift64, seed `0x72d2def1a7e`: repeated names, random names of every kind of
  character up to 500 long, two-, three- and four-byte UTF-8; every tenth with the real tail of
  the page), and the page tail as the build.rs fallback writes it.
- `src/store.rs`: the page of every version carries exactly the `GET /s` of that version.
- `test/e2e.py`: at no registrations, after one, after a cancellation, at every place taken, for
  a name of every printable character but `,` and `<` (plus UTF-8 letters), and for a name with
  `<` (empty slot): the plain page is `server --page` with the body of `/s` in its slot, and the
  gzip page decodes to that plain page in Python's `gzip`, Python's `zlib` (one member, nothing
  after it), the system's `gzip -t` and `zcat`. The same decoders run after every one of the 90
  registrations that fill the races one at a time. The ETag stays when nothing changed, changes
  with the state, and an old one gets the whole page.
- `./scripts/dev.sh front sync` in a real Chromium: loaded as the server sends it, the first load
  is the one request `GET /` and no state question; loaded with the slot emptied by the test
  proxy, the page falls back to one `GET /s`.
- `./scripts/dev.sh size`: "first visit, full state: 1 requests".
- `PAGE_GZIP=off ./scripts/dev.sh build`: the gzip page decodes with `gzip -dc` to exactly the
  plain page, with `Content-Encoding: gzip`.
