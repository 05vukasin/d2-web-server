# The page carries the state: one request for a first visit

Issue #71. Before it, a first visit was two requests, each on its own TCP connection (the
server answers one request per connection): `GET /` for the page, then `GET /s` for the state.
Now the page arrives with the current state inside it, so the visitor sees the list as soon as
the page is there, one round trip earlier.

| first visit, every place taken | requests | bytes on the wire (headers and bodies) |
|---|---|---|
| before (#71) | 2: `GET /` and `GET /s` | 19,805 |
| after | 1: `GET /` | 19,820 |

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
1      00                                 stored block, not final
2      LEN, little endian                 = len(HEAD) + len(STATE)
2      NLEN = LEN xor 0xFFFF
LEN    HEAD, then STATE
D      TAIL_DEFLATE                       made at build time; its last block is marked final
4      CRC-32 of HEAD + STATE + TAIL
4      len(HEAD + STATE + TAIL), little endian
```

This is one valid gzip member, for three reasons:

1. **The seam is on a byte boundary.** The gzip header is 10 whole bytes and a stored block ends
   on a byte boundary by construction, so the first block of TAIL_DEFLATE starts at bit 0 of a
   byte, exactly where it started when `gzip` wrote it after its own header. No bit has to be
   shifted.
2. **The first half ends correctly.** The stored block is marked *not* final, so the decoder goes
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

(The issue counted 29 bytes; the list above is 28.)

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
| gzip body assembled (HEAD + STATE copied into the stored block, TAIL_DEFLATE copied) | H + S + D + 23 |
| both bodies copied once more behind their headers (`Wire::build`) | P + S + H + S + D + 23 |

At full state (S = 1,879 B) that is 99,328 B hashed (2 × 49,664) and 138,574 B copied
(2 × (49,664 + 19,623)); at empty state (S = 64 B) 95,698 B hashed and 131,314 B copied. No
compressor runs. Nothing of this happens per request: a request for the page copies a pointer to
the prepared answer, and allocates nothing (`alloc_page_200`, `alloc_page_304` in
`src/alloc_count.rs`).

Memory: each published set of prepared answers now holds its own page, plain and gzip, 49,664 + 19,623 B
at full state, 47,849 + 17,808 B at empty state (before #71 all sets shared one static page). A set lives until the last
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
- the state changed: the whole new page (gzip, 19,820 B with headers at full state), where before #71 it got
  the 113-byte 304 and then asked `GET /s` (or `/s/<N>`) for the state.

So a returning visitor after a change pays the page again instead of the state; one who comes
back with nothing changed pays the same as before. With a few hundred changes in the life of the
site, most revalidations between changes still get the 304.

## The page side

`ask` in `static/js/state.js` takes its first answer from the slot when it has text, otherwise
from `GET /s` (#39); after that it asks only "anything new since N?". The first question is
planned BASE (15 s, jittered) after the load (#40). `hasMine` is true only after this device has
registered (localStorage `mine` = `1`, or a registration in this tab), so a device that never
registered never asks `/api/mine`: a first visit is exactly one request.

## How it is checked

- `src/assets/gzip.rs`: the bytes of a stored block, the split of a long input, the toy member.
- `src/assets.rs`: the page is HEAD + state + TAIL; the gzip body is the header, one stored
  block, TAIL_DEFLATE, CRC and length, for a state made of every character the slot accepts; a
  state with `<`, NUL, CR, invalid UTF-8 or over 60,000 B leaves the slot empty; the entity tag
  follows the state.
- `src/store.rs`: the page of every version carries exactly the `GET /s` of that version.
- `test/e2e.py`: at no registrations, after one, after a cancellation, at every place taken, for
  a name of every printable character but `,` and `<` (plus UTF-8 letters), and for a name with
  `<` (empty slot): the plain page is `server --page` with the body of `/s` in its slot, and the
  gzip page decodes to that plain page in Python's `gzip`, Python's `zlib` (one member, nothing
  after it), the system's `gzip -t` and `zcat`. The ETag stays when nothing changed, changes with
  the state, and an old one gets the whole page.
- `./scripts/dev.sh front sync` in a real Chromium: loaded as the server sends it, the first load
  is the one request `GET /` and no state question; loaded with the slot emptied by the test
  proxy, the page falls back to one `GET /s`.
- `./scripts/dev.sh size`: "first visit, full state: 1 requests".
