# The QR code

The cash desk scans one QR code per registration. This document says what is inside it, how
`src/qr.rs` builds it, why the mask is fixed, and how to check all of it with `test/qr_lab.py`.
Every number is marked **measured** (printed by the command shown next to it, run on the
development laptop on 2026-12-22), **computed** (arithmetic shown), **source** (from the cited
document) or **estimate**.

## Status

| Part | Where | State |
|---|---|---|
| Encoder, worked example, vectors | `src/qr.rs`, `test/qr_vectors.txt` (#75) | in the code |
| Checks and the mask measurement | `test/qr_lab.py` (#79) | in the code |
| The API sends the matrix as `"qr"` with every own registration | #76 | not merged yet |
| The page draws the matrix; no script loader | #77 | not merged yet |
| `static/qr.js`, the `/qr.js` route and the third-party notice removed | #78 | not merged yet |

Until #77 is merged the page still loads `static/qr.js` (qrcode-generator 1.4.4,
20,387 B, gzip 7,359 B, **measured**: `stat -c %s static/qr.js`, `gzip -9 -n < static/qr.js | wc -c`)
and encodes `MARATON2027;BR=101;TRKA=21;REF=ABCD1234`, 39 bytes, a 29x29 symbol (version 3,
**measured**: `qrencode -8 -l M -m 0 -t ASCII -o - '<text>' | wc -l` prints 29).

## What is inside and why

The text is `<start number> <payment reference>`, for example `101 ABCD1234`. The cash desk needs
which registration and proof that the holder owns it; nothing else. Race and fee are derived by
the server from the start number, because a flag inside an unsigned code could be forged by
re-encoding it. The characters are digits, `A`-`F` and one space, which a keyboard-type scanner
types correctly on any keyboard layout. The longest text, `65535 FFFFFFFF`, is 14 bytes.

## Symbol parameters

| Parameter | Value | |
|---|---|---|
| Version | 1, 21x21 modules: one Reed-Solomon block, no alignment pattern, no version information | source: ISO 6.3 |
| Error correction | level M, about 15 % of codewords recoverable | source: ISO 7.5.1 |
| Mode | byte: indicator `0100`, 8-bit length | source: ISO 7.4.5 |
| Codewords | 26 = 16 data + 10 error correction | source: Thonky error-correction table, row 1-M |
| Mask | 7, always (see "Mask") | decision |
| Format information | `100101010100000` = 0x4AA0 (level M, mask 7) | source: Thonky format tables; computed in the unit test `fixed_patterns_are_consistent` |

Capacity of version 1 in characters (source: Thonky character capacities; ISO Table 7):

| Level | Numeric | Alphanumeric | Byte |
|---|---|---|---|
| L | 41 | 25 | 17 |
| M | 34 | 20 | **14** |
| Q | 27 | 16 | 11 |
| H | 17 | 10 | 7 |

Check of the M/byte cell (**measured**): `qrencode -8 -l M -m 0 -t ASCII -o - 12345678901234 | wc -l`
prints 21 (version 1); with `123456789012345` (15 bytes) it prints 25 (version 2).

## The steps, with the worked example `101 ABCD1234`

All numbers in this section are **measured** with `python3 test/qr_lab.py show "101 ABCD1234"`;
the unit test `worked_example` in `src/qr.rs` asserts the same values.

1. **Bit stream** (ISO 7.4.5, 7.4.9, 7.4.10). `0100` (byte mode), the length 12 as 8 bits, the
   12 bytes, the terminator `0000`: 4 + 8 + 96 + 4 = 112 bits = 14 codewords (**computed**). Two
   pad codewords `EC 11` make 16:
   `40 C3 13 03 12 04 14 24 34 43 13 23 33 40 EC 11`.
   In bits, `40 C3 13` is `0100` (mode) `00001100` (12) `00110001` (`1` = 0x31) `0011…`: every
   byte of the text sits four bits to the right of a codeword boundary.
2. **Reed-Solomon** (ISO 7.5.2, Annex A). The remainder of data(x)·x^10 divided by the generator
   polynomial of degree 10 over GF(256) (field polynomial 0x11D):
   `17 DF AB 83 4E 25 AC 3E 14 71`.
3. **Fixed patterns** (ISO 6.3, 7.9, Annex C). Three finder squares with separators, two timing
   lines, the dark module at row 13, column 8, two copies of the format information. They do not
   depend on the text, so `src/qr.rs` writes them as the constants `FIXED` and `RESERVED`; the
   latter leaves 441 − 233 = 208 data modules = 26 × 8 bits (**computed**, asserted by a unit test).
4. **Placement** (ISO 7.7.3). The 208 bits, most significant first, in two-module-wide columns
   from the bottom right, up, down, up…; column 6 is skipped.
5. **Mask** (ISO 7.8). A data module is flipped where `((row + col) % 2 + (row * col) % 3) % 2 == 0`.
6. **Format information** (ISO 7.9, Annex C): level `00`, mask `111`, 10 BCH check bits, XOR
   `0x5412` → 0x4AA0.

The result, 222 dark modules of 441 (**measured**: `... show "101 ABCD1234" | grep -o '#' | wc -l`):

```
    012345678901234567890
 0  #######..#.#..#######
 1  #.....#...#...#.....#
 2  #.###.#..#..#.#.###.#
 3  #.###.#...##..#.###.#
 4  #.###.#...###.#.###.#
 5  #.....#.###...#.....#
 6  #######.#.#.#.#######
 7  .........#...........
 8  #..#.##.##.###.#.....
 9  ##.#.#.#.###...#.#..#
10  ....###....#.###..###
11  .#.###.#.#..###.#...#
12  ..#.###..#.#.#..##..#
13  ........#.##...###.##
14  #######...####.##.#..
15  #.....#.#.##.#.###.#.
16  #.###.#...###........
17  #.###.#.##.#####...##
18  #.###.#.....#..##.#.#
19  #.....#...#.#...#....
20  #######.#######.####.
```

As 21 rows of 6 hex digits (bit 20 = leftmost module, 1 = dark), the form #76 sends to the page:
`1fca7f10444117495d17465d17475d105c411fd57f00080012dba01aae2901c2e70ba9d105ca9900163b1fc7b41056ba174700175be31741351045101fdfde`.

## Correctness

`python3 test/qr_lab.py check` takes every line of `test/qr_vectors.txt`, encodes its text with
`qrencode -8 -l M -v 1 -m 0 -t ASCII`, compares the 126 hex digits, compares the script's own
encoder, and decodes the stored matrix with zbar and ZXing. **Measured**: 17 vectors, 0 with a
difference (qrencode 4.1.1, zbar 0.23.93). The unit test `matches_reference_encoders` checks the
same 17 lines against `src/qr.rs` on every `./scripts/dev.sh check`.

New vectors: `python3 test/qr_lab.py find 200 7` prints, in the vectors format, the payloads for
which qrencode chose mask 7 by itself (**measured**: 18 of 200).

## Mask: why one fixed pattern

The standard lets an encoder try all eight masks and keep the one with the lowest penalty
(ISO 7.8.3). A reader does not care: the format information names the mask. So the question is
only whether a fixed mask reads as well as a chosen one.

`python3 test/qr_lab.py masks 400 41` builds every payload with each mask and with qrencode's own
choice, draws it at 8 pixels per module with a 4-module quiet zone, passes it through five
ImageMagick distortions (perspective + blur 3.0, the same with blur 3.5, rotate 8° + shrink to
30 % = 2.4 px per module, rotate 3° + 25 % = 2.0 px per module, rotate 30° + blur 3.2) and decodes
it with zbar and ZXing. **Measured**, successes of 4,000 (400 payloads × 5 distortions × 2 decoders):

| Mask | 0 | 1 | 2 | 3 | 4 | 5 | 6 | **7** | qrencode's choice |
|---|---|---|---|---|---|---|---|---|---|
| zbar, of 2,000 | 1647 | 1663 | 1118 | 1463 | 1604 | 1178 | 1505 | **1703** | 1379 |
| ZXing, of 2,000 | 1827 | 1920 | 1864 | 1855 | 1915 | 1889 | 1898 | **1931** | 1879 |
| both, of 4,000 | 3474 | 3583 | 2982 | 3318 | 3519 | 3067 | 3403 | **3634** | 3258 |

qrencode chose masks 0..7 for these payloads 36, 0, 119, 115, 7, 9, 83 and 31 times, and every
one of its 400 matrices equals the script's encoder with the same mask (first lines of the same
output). Mask 7 decodes best with both decoders; mask 2, the one qrencode chose most often, is
the worst; the mask qrencode chose scores below six of the eight fixed masks. Undistorted images
decoded in every case, with every mask (rows `clean`). The run uses 12 parallel workers; it is
not a speed test, but do not run it during a build.

For comparison only, not reproduced by a command here: the planning run reported in #75 (a
prototype of this script with other random payloads) gave 3668, 3669, 2890, 3522, 3134, 3640,
3646, 3803 for masks 0..7. Both runs put 7 at the top, 2 at the bottom and qrencode's choice
below 7; they differ in the middle (mask 4 was second worst then, mask 5 is now).

Decision: the encoder uses mask 7 always and has no penalty code (about 50 lines less, estimate).
**Limit:** the distortions are synthetic, not a camera pointed at a phone screen.

## How the page draws it

Design (#76, #77; not merged yet): the API adds `"qr":"<126 hex digits>"` to every own
registration (`POST /api/register`, `GET /api/mine`, `POST /api/lookup`, never `/api/state`),
computed on every call and stored nowhere. The popup "MOJ QR" turns the 21 rows into 441 cells,
merges each horizontal run into one SVG path segment and draws it with a 4-module quiet zone
(view box 29x29, required by DENSO WAVE), at most 261 CSS pixels wide (9 px per module, a
design value of #77, not measured). The
colours are literal, `#fff` and `#121826`, not theme variables: a QR code must stay dark on light
in the night theme. Under the code the page prints `REF <reference>` for typing by hand.
No request is made and nothing is encoded in the browser.

## Checking a code by hand

- In a terminal, for a phone camera: `qrencode -8 -l M -v 1 -t ANSIUTF8 "101 ABCD1234"`.
- Encode and decode without files: `qrencode -8 -l M -v 1 -o - "101 ABCD1234" | zbarimg -q --raw -`
  prints `101 ABCD1234` (**measured**).
- After #76: `qr` from `/api/mine` must equal the `hex:` line of `qr_lab.py show "<num> <ref>"`.
- After #77: open "MOJ QR"; a phone camera reads `<num> <ref>`, the reference printed below it.

## Sources

- ISO/IEC 18004:2015 (not free; clause numbers from memory): 6.3 symbol structure, 7.4.5 byte
  mode, 7.4.9 terminator, 7.4.10 codeword conversion, 7.5 error correction, 7.7.3 placement,
  7.8 masking, 7.9 and Annex C format information, Annex A generator polynomials.
- Thonky QR code tutorial, https://www.thonky.com/qr-code-tutorial/ : `data-encoding`,
  `character-capacities`, `error-correction-table`, `error-correction-coding`,
  `module-placement-matrix`, `mask-patterns`, `format-version-tables` (checked 2026-12-22).
- Project Nayuki, "Creating a QR Code step by step",
  https://www.nayuki.io/page/creating-a-qr-code-step-by-step
- DENSO WAVE on the quiet zone, https://www.qrcode.com/en/howto/code.html
