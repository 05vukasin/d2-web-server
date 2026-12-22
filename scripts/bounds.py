#!/usr/bin/env python3
"""How small could a file be? For each file prints one line:

    NAME raw=BYTES h0=BITS_PER_BYTE h0_bound=BYTES gzip9=.. brotli11=.. zstd19=.. xz9e=..

raw is the size; h0 is the order-0 entropy of its bytes, and h0_bound = ceil(h0 * raw / 8) is the
smallest size a coder that treats every byte on its own could reach. Real compressors use context
and repetition and beat it (docs/COST_MODEL.md explains the three kinds of bound). The last four
columns are the sizes after the best general compressors, `na` when a tool is not installed.

    python3 scripts/bounds.py FILE...
    ./.bin/server --page | python3 scripts/bounds.py -      # the page as served (FILE "-" is stdin)

Only the standard library; the compressors read standard input and write standard output, so
nothing is written to disk.
"""
import collections
import math
import shutil
import subprocess
import sys

# Column name, command. Each reads standard input and writes the compressed bytes to standard output.
COMPRESSORS = (
    ("gzip9", ["gzip", "-9c"]),
    ("brotli11", ["brotli", "-c", "-q", "11", "-w", "24"]),
    ("zstd19", ["zstd", "-19", "-c", "-q"]),
    ("xz9e", ["xz", "-9e", "-c"]),
)


def entropy0(data):
    """Order-0 entropy in bits per byte: -sum p log2 p over the byte frequencies."""
    n = len(data)
    if n == 0:
        return 0.0
    return -sum(c / n * math.log2(c / n) for c in collections.Counter(data).values())


def compressed_size(command, data):
    if shutil.which(command[0]) is None:
        return "na"
    done = subprocess.run(command, input=data, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
    return str(len(done.stdout)) if done.returncode == 0 else "na"


def line(name, data):
    h = entropy0(data)
    parts = ["%s raw=%d h0=%.3f h0_bound=%d" % (name, len(data), h, math.ceil(h * len(data) / 8))]
    parts += ["%s=%s" % (column, compressed_size(command, data)) for column, command in COMPRESSORS]
    return " ".join(parts)


def main(paths):
    if not paths:
        print(__doc__.strip(), file=sys.stderr)
        sys.exit(2)
    for path in paths:
        if path == "-":
            data = sys.stdin.buffer.read()
        else:
            try:
                with open(path, "rb") as f:
                    data = f.read()
            except OSError as e:
                print("bounds: %s: %s" % (path, e.strerror), file=sys.stderr)
                sys.exit(2)
        print(line(path, data))


if __name__ == "__main__":
    main(sys.argv[1:])
