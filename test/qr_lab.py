#!/usr/bin/env python3
"""The QR laboratory: check the stored vectors, make new ones, repeat the mask measurement.

The server's encoder (src/qr.rs) draws one fixed symbol: version 1, level M, byte mode, mask 7.
This script backs the two claims it rests on (docs/QR.md):

  python3 test/qr_lab.py check              every line of test/qr_vectors.txt against qrencode,
                                            then decoded by zbar and ZXing; exit 1 on a difference
  python3 test/qr_lab.py find N [seed]      N random payloads "<number> <8 hex digits>"; print, in
                                            the vectors format, those where qrencode chose mask 7
  python3 test/qr_lab.py masks N [seed]     the mask measurement: every payload with each of the
                                            eight masks and with qrencode's own choice, distorted,
                                            decoded by both decoders; successes per mask
  python3 test/qr_lab.py show <text> [mask] the codewords and the matrix (mask 7 by default)

Only the Python standard library, plus these programs when they are installed: qrencode, zbarimg,
ZXingReader and magick (ImageMagick 7). Each sub-command says which ones it found and skips what
it cannot do. Images go to the programs through pipes; the script creates no files.

The small encoder below takes the mask as a parameter, because src/qr.rs has only mask 7. It is
the one used during planning and it produces the same matrices as src/qr.rs for mask 7
(`check` compares it with every stored vector as well).
"""

import os
import random
import shutil
import subprocess
import sys
from concurrent.futures import ThreadPoolExecutor

VECTORS = os.path.join(os.path.dirname(os.path.abspath(__file__)), "qr_vectors.txt")
TOOLS = ("qrencode", "zbarimg", "ZXingReader", "magick")

# ---------------------------------------------------------------------------------------------
# The encoder: version 1, level M, byte mode, any mask (ISO/IEC 18004:2015 7.4 to 7.9)
# ---------------------------------------------------------------------------------------------

N = 21
FORMAT = [0x5412, 0x5125, 0x5E7C, 0x5B4B, 0x45F9, 0x40CE, 0x4F97, 0x4AA0]   # level M, masks 0..7
MASKS = [lambda r, c: (r + c) % 2 == 0, lambda r, c: r % 2 == 0, lambda r, c: c % 3 == 0,
         lambda r, c: (r + c) % 3 == 0, lambda r, c: (r // 2 + c // 3) % 2 == 0,
         lambda r, c: (r * c) % 2 + (r * c) % 3 == 0, lambda r, c: ((r * c) % 2 + (r * c) % 3) % 2 == 0,
         lambda r, c: ((r + c) % 2 + (r * c) % 3) % 2 == 0]
# The two copies of the 15 format bits, bit 0 first, as (row, column).
FMT1 = [(0,8),(1,8),(2,8),(3,8),(4,8),(5,8),(7,8),(8,8),(8,7),(8,5),(8,4),(8,3),(8,2),(8,1),(8,0)]
FMT2 = [(8,20),(8,19),(8,18),(8,17),(8,16),(8,15),(8,14),(8,13),(14,8),(15,8),(16,8),(17,8),(18,8),(19,8),(20,8)]
# Generator polynomial for 10 error-correction codewords, highest power first, without the 1.
GEN = [216, 194, 159, 111, 199, 94, 95, 113, 157, 193]


def gf_mul(a, b):
    """Multiplication in GF(256) with the field polynomial 0x11D (shift and XOR, no tables)."""
    r = 0
    while b:
        if b & 1: r ^= a
        a <<= 1
        if a & 0x100: a ^= 0x11D
        b >>= 1
    return r


def codewords(data):
    """16 data codewords plus 10 error-correction codewords for at most 14 bytes."""
    bits = (0b0100 << 8 | len(data))                     # byte mode, 8-bit length
    for byte in data: bits = bits << 8 | byte
    bits <<= 4                                           # terminator
    for i in range(14 - len(data)): bits = bits << 8 | (0xEC, 0x11)[i % 2]
    d = list(bits.to_bytes(16, "big"))
    ec = [0] * 10                                        # remainder of the polynomial division
    for x in d:
        f = x ^ ec[0]; ec = ec[1:] + [0]
        for i in range(10): ec[i] ^= gf_mul(GEN[i], f)
    return d + ec


def matrix(data, mask):
    """The symbol as 21 lists of 0/1 (1 = dark)."""
    m = [[0] * N for _ in range(N)]; fn = [[0] * N for _ in range(N)]
    for r0, c0 in ((0, 0), (0, 14), (14, 0)):          # finder patterns with their separators
        for r in range(-1, 8):
            for c in range(-1, 8):
                if 0 <= r0 + r < N and 0 <= c0 + c < N:
                    inside = 0 <= r <= 6 and 0 <= c <= 6
                    m[r0 + r][c0 + c] = int(inside and (r in (0, 6) or c in (0, 6) or (2 <= r <= 4 and 2 <= c <= 4)))
                    fn[r0 + r][c0 + c] = 1
    for i in range(8, 13):                              # timing patterns
        m[6][i] = m[i][6] = int(i % 2 == 0); fn[6][i] = fn[i][6] = 1
    m[13][8] = 1; fn[13][8] = 1                         # dark module
    for k in range(15):                                 # format information, two copies
        for r, c in (FMT1[k], FMT2[k]): m[r][c] = FORMAT[mask] >> k & 1; fn[r][c] = 1
    bits = [(x >> (7 - k)) & 1 for x in codewords(data) for k in range(8)]
    i, col, up = 0, N - 1, True                         # zig-zag in column pairs from the right
    while col > 0:
        if col == 6: col -= 1
        for r in (range(N - 1, -1, -1) if up else range(N)):
            for c in (col, col - 1):
                if not fn[r][c]:
                    m[r][c] = bits[i] ^ int(MASKS[mask](r, c)); i += 1
        up, col = not up, col - 2
    return m


def to_hex(m):
    """The API's form: every row as 6 lowercase hex digits, leftmost module = bit 20."""
    return "".join("%06x" % int("".join(map(str, row)), 2) for row in m)


def from_hex(code):
    return [[int(code[6 * r:6 * r + 6], 16) >> (20 - c) & 1 for c in range(N)] for r in range(N)]


def mask_of(m):
    """The mask named by the format information (first copy), or None if it is not level M."""
    value = sum(m[r][c] << k for k, (r, c) in enumerate(FMT1))
    return FORMAT.index(value) if value in FORMAT else None


# ---------------------------------------------------------------------------------------------
# The programs
# ---------------------------------------------------------------------------------------------

def found_tools(wanted):
    """Print which of the wanted programs are installed and return them as a set."""
    have = {t for t in wanted if shutil.which(t)}
    print("# tools: " + ", ".join(t + (" found" if t in have else " not installed") for t in wanted))
    return have


def qrencode(text):
    """The matrix qrencode draws for the text (version 1, level M, its own mask), or None."""
    out = subprocess.run(["qrencode", "-8", "-l", "M", "-v", "1", "-m", "0", "-t", "ASCII", "-o", "-", text],
                         capture_output=True).stdout.decode()
    rows = [line[0::2] for line in out.splitlines() if line]   # two characters per module
    if len(rows) != N or any(len(row) != N for row in rows):
        return None
    return [[int(ch == "#") for ch in row] for row in rows]


def pgm(m, scale=8, quiet=4):
    """The matrix as a binary greyscale image (PGM, P5) with a quiet zone, built in memory."""
    side = N + 2 * quiet
    out = bytearray(b"P5\n%d %d\n255\n" % (side * scale, side * scale))
    for r in range(side):
        line = bytearray()
        for c in range(side):
            dark = quiet <= r < quiet + N and quiet <= c < quiet + N and m[r - quiet][c - quiet]
            line += (b"\x00" if dark else b"\xff") * scale
        out += bytes(line) * scale
    return bytes(out)


def decode(tool, image):
    """The bytes a decoder reads from a PGM image (b"" if it reads nothing)."""
    if tool == "zbarimg":
        cmd = ["zbarimg", "-q", "--raw", "-"]
    else:
        cmd = ["ZXingReader", "-bytes", "/dev/stdin"]
    out = subprocess.run(cmd, input=image, capture_output=True).stdout
    return out[:-1] if out.endswith(b"\n") else out


def distort(image, args):
    """The image passed through ImageMagick with the given arguments, again as PGM."""
    return subprocess.run(["magick", "pgm:-", "-background", "white"] + args + ["-depth", "8", "pgm:-"],
                          input=image, capture_output=True).stdout


# The distortions used in planning (#75). 29 modules x 8 pixels = 232 pixels per side.
CONDITIONS = [
    ("persp+blur3.0", ["-virtual-pixel", "white", "-distort", "Perspective",
                       "0,0 20,10  232,0 215,25  232,232 232,215  0,232 5,225", "-blur", "0x3"]),
    ("persp+blur3.5", ["-virtual-pixel", "white", "-distort", "Perspective",
                       "0,0 20,10  232,0 215,25  232,232 232,215  0,232 5,225", "-blur", "0x3.5"]),
    ("rot8+30%", ["-rotate", "8", "-resize", "30%"]),
    ("rot3+25%", ["-rotate", "3", "-resize", "25%"]),
    ("rot30+blur3.2", ["-rotate", "30", "-blur", "0x3.2"]),
]


def payloads(n, seed):
    rng = random.Random(seed)
    return ["%d %08X" % (rng.randint(1, 65535), rng.getrandbits(32)) for _ in range(n)]


# ---------------------------------------------------------------------------------------------
# Sub-commands
# ---------------------------------------------------------------------------------------------

def cmd_check():
    have = found_tools(TOOLS[:3])
    if "qrencode" not in have:
        print("qrencode is not installed")
        return 2
    decoders = [t for t in ("zbarimg", "ZXingReader") if t in have]
    for t in ("zbarimg", "ZXingReader"):
        if t not in have:
            print("# skipped: decoding with %s" % t)
    bad = 0
    with open(VECTORS, encoding="utf-8") as f:
        lines = [line.rstrip("\n") for line in f if line.strip() and not line.startswith("#")]
    for line in lines:
        text, code = line[:-127], line[-126:]           # one separator character, then 126 digits
        notes = []
        ref = qrencode(text)
        notes.append("qrencode " + ("same" if ref and to_hex(ref) == code else "DIFFERENT"))
        ours = to_hex(matrix(text.encode(), 7))
        notes.append("qr_lab " + ("same" if ours == code else "DIFFERENT"))
        image = pgm(from_hex(code))
        for t in decoders:
            notes.append(t + " " + ("reads it" if decode(t, image) == text.encode() else "DIFFERENT"))
        bad += any("DIFFERENT" in n for n in notes)
        print("%-16s %s" % (text, ", ".join(notes)))
    print("# %d vectors, %d with a difference" % (len(lines), bad))
    return 1 if bad else 0


def cmd_find(n, seed):
    if "qrencode" not in found_tools(TOOLS[:1]):
        print("# skipped: qrencode is not installed, so its choice of mask is unknown")
        return 0
    hits = 0
    for text in payloads(n, seed):
        m = qrencode(text)
        if m and mask_of(m) == 7:
            print("%s\t%s" % (text, to_hex(m)))
            hits += 1
    print("# %d of %d payloads got mask 7 from qrencode" % (hits, n))
    return 0


def cmd_masks(n, seed):
    have = found_tools(TOOLS)
    decoders = [t for t in ("zbarimg", "ZXingReader") if t in have]
    if not decoders:
        print("# skipped: no decoder installed (zbarimg, ZXingReader), nothing to measure")
        return 0
    conditions = [("clean", None)]
    if "magick" in have:
        conditions += CONDITIONS
    else:
        print("# skipped: distortions, magick is not installed; only undistorted images")
    columns = [str(k) for k in range(8)]
    if "qrencode" in have:
        columns.append("qrencode")
    else:
        print("# skipped: the qrencode column, qrencode is not installed")

    texts = payloads(n, seed)
    symbols = []                                        # (text, column, matrix)
    chosen = [0] * 8                                    # how often qrencode chose each mask
    mismatch = 0                                        # qrencode differs from our encoder
    for text in texts:
        for k in range(8):
            symbols.append((text, str(k), matrix(text.encode(), k)))
        if "qrencode" in have:
            m = qrencode(text)
            k = mask_of(m)
            chosen[k] += 1
            mismatch += to_hex(m) != to_hex(matrix(text.encode(), k))
            symbols.append((text, "qrencode", m))

    def job(item):
        (text, column, m), (cond, args) = item
        image = pgm(m)
        if args:
            image = distort(image, args)
        return column, cond, [decode(t, image) == text.encode() for t in decoders]

    jobs = [(s, c) for s in symbols for c in conditions]
    ok = {}                                             # (condition, decoder, column) -> successes
    with ThreadPoolExecutor(max_workers=12) as pool:
        for column, cond, results in pool.map(job, jobs):
            for t, good in zip(decoders, results):
                key = (cond, t, column)
                ok[key] = ok.get(key, 0) + good

    print("# %d payloads, seed %d; successes of %d per cell" % (n, seed, n))
    if "qrencode" in have:
        print("# qrencode chose masks 0..7: %s; matrices different from qr_lab's: %d"
              % (" ".join(map(str, chosen)), mismatch))
    print("%-28s" % "condition / decoder" + "".join("%9s" % c for c in columns))
    for cond, _ in conditions:
        for t in decoders:
            print("%-28s" % (cond + " / " + t) + "".join("%9d" % ok.get((cond, t, c), 0) for c in columns))
    distorted = [cond for cond, _ in conditions if cond != "clean"]
    if distorted:
        total = n * len(distorted) * len(decoders)
        for t in decoders:
            print("%-28s" % ("distorted / " + t) +
                  "".join("%9d" % sum(ok.get((d, t, c), 0) for d in distorted) for c in columns))
        print("%-28s" % ("distorted, of %d" % total) +
              "".join("%9d" % sum(ok.get((d, t, c), 0) for d in distorted for t in decoders) for c in columns))
    return 0


def cmd_show(text, mask):
    data = text.encode()
    if len(data) > 14:
        print("%d bytes do not fit: version 1, level M holds 14" % len(data))
        return 1
    cw = codewords(data)
    m = matrix(data, mask)
    print("text:             %r, %d bytes" % (text, len(data)))
    print("data codewords:   " + " ".join("%02X" % x for x in cw[:16]))
    print("error correction: " + " ".join("%02X" % x for x in cw[16:]))
    print("mask:             %d, format information 0x%04X = %s" % (mask, FORMAT[mask], format(FORMAT[mask], "015b")))
    print("hex:              " + to_hex(m))
    print("    " + "".join(str(c % 10) for c in range(N)))
    for r, row in enumerate(m):
        print("%2d  %s" % (r, "".join("#" if x else "." for x in row)))
    return 0


def main(argv):
    usage = "usage: qr_lab.py check | find N [seed] | masks N [seed] | show <text> [mask]"
    if not argv:
        print(usage)
        return 2
    cmd, rest = argv[0], argv[1:]
    if cmd == "check" and not rest:
        return cmd_check()
    if cmd in ("find", "masks") and 1 <= len(rest) <= 2:
        return (cmd_find if cmd == "find" else cmd_masks)(int(rest[0]), int(rest[1]) if len(rest) > 1 else 41)
    if cmd == "show" and 1 <= len(rest) <= 2:
        return cmd_show(rest[0], int(rest[1]) if len(rest) > 1 else 7)
    print(usage)
    return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
