#!/usr/bin/env python3
"""Decodes gzip members written by the server's encoder with decoders that share no code with it.

  python3 test/deflate_check.py DIR

DIR holds pairs `<k>.gz` and `<k>.plain`: a gzip member and the bytes it must decode to. The unit
test `generated_members_decode_in_independent_decoders` in src/assets.rs writes them (thousands of
generated states, the corners, the build.rs fallback) and runs this script; see docs/PAGE.md.

Each member is decoded by Python's zlib (which must end exactly at the end of the member, with no
byte left over) and by Python's gzip module (which checks the CRC-32 and the length), and compared
byte for byte. Then all members, one after the other, go through the system's `gzip -t` (every
member's CRC-32 and length) and `zcat`, whose output must be all the plain files in the same order.
Prints the number of members and exits with status 1 on the first difference.
"""
import gzip
import subprocess
import sys
import zlib
from pathlib import Path


def main():
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    folder = Path(sys.argv[1])
    count = len(list(folder.glob("*.gz")))
    members, plains = [], []
    for k in range(count):
        gz = (folder / f"{k}.gz").read_bytes()
        plain = (folder / f"{k}.plain").read_bytes()
        d = zlib.decompressobj(16 + zlib.MAX_WBITS)
        try:
            out = d.decompress(gz)
        except zlib.error as e:
            sys.exit(f"member {k}: zlib: {e}")
        if not d.eof or d.unused_data or out != plain:
            sys.exit(f"member {k}: zlib eof={d.eof}, {len(d.unused_data)} B left, equal={out == plain}")
        try:
            if gzip.decompress(gz) != plain:
                sys.exit(f"member {k}: gzip module decodes to other bytes")
        except (OSError, EOFError) as e:
            sys.exit(f"member {k}: gzip module: {e}")
        members.append(gz)
        plains.append(plain)
    stream = b"".join(members)
    t = subprocess.run(["gzip", "-t"], input=stream, capture_output=True)
    if t.returncode != 0:
        sys.exit(f"gzip -t: {t.stderr.decode(errors='replace')}")
    z = subprocess.run(["zcat"], input=stream, capture_output=True)
    if z.returncode != 0 or z.stdout != b"".join(plains):
        sys.exit(f"zcat: status {z.returncode}, equal={z.stdout == b''.join(plains)}")
    print(f"{count} members: zlib, gzip, gzip -t and zcat give the plain bytes")


if __name__ == "__main__":
    main()
