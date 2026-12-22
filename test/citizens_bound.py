#!/usr/bin/env python3
"""How close is citizens.bin to its information bound?

  python3 test/citizens_bound.py [PATH]        (PATH defaults to data/citizens.bin)

Reads a GRD2 file (the layout is described at the top of src/citizens.rs), writes nothing, and
prints:

1. the information bound: how many bits per person the data really contains, computed from the
   distribution of serial numbers and names (Shannon entropy);
2. a comparison of encodings: the real file, the older layouts and several layouts that are only
   computed here, each against the bound.

docs/CITIZENS.md explains every number. Needs numpy, like test/gen_citizens.py.
"""
import hashlib
import heapq
import math
import struct
import sys
import zlib
from pathlib import Path

import numpy as np

DEFAULT = Path(__file__).resolve().parent.parent / "data" / "citizens.bin"

# The header of the old 5-byte layout GRD1 (#7 replaced it): its records started at this offset.
# The two "fixed" rows of the comparison are computed from it, as the issue that asked for this
# script specifies.
GRD1_HEADER = 71_565
# Bits in the name pair of GRD2: first * n_last + last < 105 * 144 = 15,120 <= 2^14.
PAIR_BITS = 14
# Serial numbers 0..999 of one region-day.
SERIALS = 1000


def log2_binomial(n, k):
    """log2 of C(n, k), through the logarithm of the gamma function (lgamma(x+1) = ln x!)."""
    return (math.lgamma(n + 1) - math.lgamma(k + 1) - math.lgamma(n - k + 1)) / math.log(2)


def entropy(counts):
    """H = -sum(p * log2 p) of a histogram, in bits. Zero counts carry no probability."""
    c = np.asarray(counts, dtype=np.float64)
    c = c[c > 0]
    p = c / c.sum()
    return float(-(p * np.log2(p)).sum())


def h2(q):
    """Entropy of a yes/no event with probability q, in bits."""
    return -q * np.log2(q) - (1 - q) * np.log2(1 - q)


def huffman_lengths(counts):
    """Code length of every symbol in an optimal (Huffman) prefix code for these counts.

    Textbook algorithm: repeatedly merge the two smallest weights; every symbol under a merged
    node gets one bit longer. Symbols that never occur get length 0 (they are left out)."""
    lengths = np.zeros(len(counts), dtype=np.int64)
    # (weight, tie-breaker, symbols under this node); the tie-breaker keeps the tuples comparable.
    heap = [(int(c), i, [i]) for i, c in enumerate(counts) if c > 0]
    heapq.heapify(heap)
    tie = len(counts)
    while len(heap) > 1:
        w1, _, s1 = heapq.heappop(heap)
        w2, _, s2 = heapq.heappop(heap)
        for s in s1 + s2:
            lengths[s] += 1
        heapq.heappush(heap, (w1 + w2, tie, s1 + s2))
        tie += 1
    return lengths


def read_file(path):
    """Parses the file into one row per person: day, region slot, serial, first, last."""
    with open(path, "rb") as f:  # read-only
        buf = f.read()
    if buf[:4] != b"GRD2":
        sys.exit(f"{path}: not a GRD2 file (it starts with {buf[:4]!r}); rebuild it with test/gen_citizens.py")
    (_, base_day, n_days, n_people, n_male, n_female, n_last, n_regions, _, names_len) = \
        struct.unpack_from("<4siIIHHHBBI", buf, 0)
    regions = list(buf[28:28 + n_regions])
    names = buf[28 + n_regions:28 + n_regions + names_len].split(b"\n")[:-1]
    assert len(names) == n_male + n_female + n_last
    index_at = 28 + n_regions + names_len
    blocks_at = index_at + 4 * (n_days + 1)
    index = np.frombuffer(buf, "<u4", n_days + 1, index_at)

    days, slots, values = [], [], []
    for d in range(n_days):
        pos = blocks_at + int(index[d])
        counts = np.frombuffer(buf, np.uint8, n_regions, pos)
        n = int(counts.sum())
        rec = np.frombuffer(buf, np.uint8, 3 * n, pos + n_regions).reshape(-1, 3).astype(np.int64)
        values.append(rec[:, 0] << 16 | rec[:, 1] << 8 | rec[:, 2])  # big-endian 24 bits
        slots.append(np.repeat(np.arange(n_regions), counts))
        days.append(np.full(n, d))
    v = np.concatenate(values)
    first, last = np.divmod(v & 0x3FFF, n_last)
    people = {
        "day": np.concatenate(days),
        "slot": np.concatenate(slots),
        "serial": v >> 14,
        "first": first,
        "last": last,
    }
    assert len(v) == n_people
    meta = dict(buf=buf, base_day=base_day, D=n_days, N=n_people, R=n_regions, regions=regions,
                n_male=n_male, n_female=n_female, n_last=n_last, names_len=names_len,
                blocks_at=blocks_at, size=len(buf))
    return meta, people


def region_day_counts(m, p):
    """counts[d, r]: people born on day d in region slot r."""
    return np.bincount(p["day"] * m["R"] + p["slot"], minlength=m["D"] * m["R"]).reshape(m["D"], m["R"])


def part1(m, p):
    """Which JMBGs exist: bits per person, by the model (a) and by counting (b)."""
    D, R, N = m["D"], m["R"], m["N"]
    counts = region_day_counts(m, p)
    per_region = counts.sum(axis=0)
    # (a) every serial number in region r is taken with probability q_r, independently.
    q = per_region / (D * SERIALS)
    model = float((D * SERIALS * h2(q)).sum())
    # (b) log2 C(1000, n) for the set once n is known, plus the information in n itself.
    lgam = np.array([log2_binomial(SERIALS, n) for n in range(256)])
    sets = float(lgam[counts].sum())
    numbers = sum(D * entropy(np.bincount(counts[:, r])) for r in range(R))
    no_regions = log2_binomial(D * R * SERIALS, N)
    return dict(model=model / N, sets=sets / N, numbers=numbers / N, no_regions=no_regions / N,
                rates=per_region / D)


def part2(m, p):
    """The names: entropy of each histogram times the people it applies to."""
    male = p["serial"] < 500
    hist_m = np.bincount(p["first"][male], minlength=m["n_male"])
    hist_f = np.bincount(p["first"][~male], minlength=m["n_female"])
    hist_l = np.bincount(p["last"], minlength=m["n_last"])
    n_men = int(male.sum())
    h_m, h_f, h_l = entropy(hist_m), entropy(hist_f), entropy(hist_l)
    bits = h_m * n_men + h_f * (m["N"] - n_men) + h_l * m["N"]
    # Independence of first and last name, for men: mutual information and the bias a finite
    # sample of truly independent names would show anyway.
    joint = np.bincount(p["first"][male] * m["n_last"] + p["last"][male])
    h_last_men = entropy(np.bincount(p["last"][male], minlength=m["n_last"]))
    mutual = h_m + h_last_men - entropy(joint)
    bias = (m["n_male"] - 1) * (m["n_last"] - 1) / (2 * n_men * math.log(2))
    return dict(n_men=n_men, h_m=h_m, h_f=h_f, h_l=h_l, per_person=bits / m["N"],
                mutual=mutual, bias=bias, hist_m=hist_m, hist_f=hist_f, hist_l=hist_l, male=male)


def days_to_bytes(m, p, bits_per_person, bits_per_day):
    """Adds every person's code length to their day, rounds every day up to whole bytes."""
    bits = np.bincount(p["day"], weights=bits_per_person, minlength=m["D"]) + bits_per_day
    return int(np.ceil(bits / 8).sum())


def rice_bits(m, p):
    """Bits per person for Rice-coded gaps, with the best k of 0..9 per region."""
    key = p["day"] * m["R"] + p["slot"]
    serial = p["serial"]
    prev = np.empty_like(serial)
    prev[0] = -1
    prev[1:] = serial[:-1]
    starts = np.ones(len(key), dtype=bool)
    starts[1:] = key[1:] != key[:-1]
    prev[starts] = -1  # the first gap of a region-day is the serial itself
    gap = serial - prev - 1
    best_k = np.zeros(m["R"], dtype=np.int64)
    best = np.full(m["R"], np.inf)
    for k in range(10):
        total = np.bincount(p["slot"], weights=(gap >> k) + 1 + k, minlength=m["R"])
        better = total < best
        best[better] = total[better]
        best_k[better] = k
    k = best_k[p["slot"]]
    return (gap >> k) + 1 + k, best_k


def encodings(m, p, names):
    """(name, bytes, computed?) for every row of the comparison."""
    N, D, R, F = m["N"], m["D"], m["R"], m["blocks_at"]
    counts = region_day_counts(m, p)
    count_bits = 8 * R  # one count byte per region per day
    pair = np.full(N, PAIR_BITS, dtype=np.float64)

    # Elias-Fano for a region-day of n people: low parts of l bits, a unary high part of
    # n + (1000 >> l) + 1 bits. l = floor(log2(1000 / n)).
    n = counts[counts > 0]
    l = np.floor(np.log2(SERIALS / n)).astype(np.int64)
    ef_per_day = np.zeros(D)
    np.add.at(ef_per_day, np.nonzero(counts > 0)[0], n * l + n + (SERIALS >> l) + 1)

    rice, best_k = rice_bits(m, p)

    # Huffman names: three codes, plus the code-length tables (one byte per name).
    len_m = huffman_lengths(names["hist_m"])
    len_f = huffman_lengths(names["hist_f"])
    len_l = huffman_lengths(names["hist_l"])
    male = names["male"]
    first_len = np.where(male, len_m[np.minimum(p["first"], m["n_male"] - 1)],
                         len_f[np.minimum(p["first"], m["n_female"] - 1)])
    huff = first_len + len_l[p["last"]]
    tables = m["n_male"] + m["n_female"] + m["n_last"]

    blocks = m["buf"][F:]
    rows = [
        ("GRD1, 5 bytes per person", GRD1_HEADER + 5 * N, False),
        ("4 bytes: region 5, serial 10, first 7, last 8 bits", GRD1_HEADER + 4 * N, False),
        ("GRD2, 3 bytes per person (the file)", m["size"], False),
        ("Bitmap of 1,000 bits per region-day + 14-bit pair",
         F + days_to_bytes(m, p, pair, R * SERIALS), True),
        ("Elias-Fano serial numbers + 14-bit pair",
         F + days_to_bytes(m, p, pair, count_bits + ef_per_day), True),
        ("Rice-coded gaps + 14-bit pair",
         F + days_to_bytes(m, p, rice + pair, count_bits), True),
        ("Rice-coded gaps + Huffman names",
         F + tables + days_to_bytes(m, p, rice + huff, count_bits), True),
        ("10-bit serial + Huffman names",
         F + tables + days_to_bytes(m, p, 10 + huff, count_bits), True),
        ("zlib level 9 over all blocks of the file", F + len(zlib.compress(blocks, 9)), False),
    ]
    extra = dict(best_k=best_k, len_m=len_m, len_f=len_f, len_l=len_l, tables=tables)
    return rows, extra


def main():
    path = Path(sys.argv[1]) if len(sys.argv) > 1 else DEFAULT
    m, p = read_file(path)
    N, D, R = m["N"], m["D"], m["R"]
    n_names = m["n_male"] + m["n_female"] + m["n_last"]
    print(f"File: {path}")
    print(f"SHA-256: {hashlib.sha256(m['buf']).hexdigest()}")
    men = int((p["serial"] < 500).sum())
    print(f"{N:,} people ({men:,} men, {N - men:,} women), {D:,} days, {R} regions; "
          f"names {m['n_male']} / {m['n_female']} / {m['n_last']}")
    print(f"Before the first block (header, regions, names, index): F = {m['blocks_at']:,} bytes")
    print(f"Kept in memory by the server: {R} region bytes + {m['names_len']:,} name bytes "
          f"+ {n_names + 1} name starts * 2 = {R + m['names_len'] + 2 * (n_names + 1):,} bytes")

    a = part1(m, p)
    print("\nPart 1, which JMBGs exist (bits per person)")
    print(f"  (a) model, 1000 * H2(q_r) per region-day: {a['model']:.4f}")
    print(f"  (b) counting: sets {a['sets']:.4f} + counts {a['numbers']:.4f} = "
          f"{a['sets'] + a['numbers']:.4f}")
    print(f"  without regions, log2 C(D*R*1000, N) / N: {a['no_regions']:.4f}")
    rates = a["rates"]
    print(f"  people per region per day: {rates.min():.2f} to {rates.max():.2f} "
          f"(region {m['regions'][int(rates.argmax())]} is the densest)")
    print("  for orientation, per person at a rate of k per thousand:")
    for k in (16, 24, 32, 64):
        q = k / SERIALS
        print(f"    {k:>2}: 1000 * H2({q}) = {SERIALS * h2(q):.2f} bits per day, "
              f"{SERIALS * h2(q) / k:.2f} per person")

    names = part2(m, p)
    print("\nPart 2, the names (bits per person it applies to)")
    print(f"  male first names:   H = {names['h_m']:.4f}  (log2 {m['n_male']} = {math.log2(m['n_male']):.3f})")
    print(f"  female first names: H = {names['h_f']:.4f}  (log2 {m['n_female']} = {math.log2(m['n_female']):.3f})")
    print(f"  last names:         H = {names['h_l']:.4f}  (log2 {m['n_last']} = {math.log2(m['n_last']):.3f})")
    print(f"  together, per person: {names['per_person']:.4f}")
    print(f"  independence check (men): mutual information {names['mutual']:.5f}, "
          f"expected sampling bias {names['bias']:.5f}, difference {abs(names['mutual'] - names['bias']):.5f}")

    bound = a["model"] + names["per_person"]
    bound_bytes = bound * N / 8
    print(f"\nBound: {bound:.4f} bits per person = {bound_bytes:,.0f} bytes = {bound_bytes / 1e6:.3f} MB")

    rows, extra = encodings(m, p, names)
    print("\nEncodings")
    print(f"  {'':<63} {'bytes':>12} {'MB':>8} {'bits/person':>12} {'x bound':>8}")
    for name, size, computed in rows:
        label = name + (" [computed]" if computed else "")
        print(f"  {label:<63} {size:>12,} {size / 1e6:>8.3f} {8 * size / N:>12.3f} "
              f"{8 * size / N / bound:>8.3f}")
    ks = extra["best_k"]
    by_k = {}
    for slot, k in enumerate(ks):
        by_k.setdefault(int(k), []).append(m["regions"][slot])
    # Long lists are summarised: in the reference file one k serves all but two regions.
    parts = []
    for k, codes in sorted(by_k.items()):
        where = f"{len(codes)} regions" if len(codes) > 4 else "region " + ", ".join(map(str, codes))
        parts.append(f"k = {k} for {where}")
    print("  best Rice k: " + "; ".join(parts))

    def span(lengths):
        used = lengths[lengths > 0]
        return f"{used.min()} to {used.max()}"
    print(f"  Huffman code lengths: male first {span(extra['len_m'])}, female first "
          f"{span(extra['len_f'])}, last {span(extra['len_l'])} bits; tables {extra['tables']} bytes")

    # Where the bits of the file go, against the bound.
    serial = 10 + 8 * R * D / N
    index = 8 * m["blocks_at"] / N
    print("\nThe file against the bound (bits per person)")
    print(f"  serial number 10 + count bytes {8 * R * D / N:.2f} = {serial:.2f} against {a['model']:.2f} "
          f"({serial - a['model']:.2f} lost)")
    print(f"  name pair {PAIR_BITS} against {names['per_person']:.2f} ({PAIR_BITS - names['per_person']:.2f} lost)")
    print(f"  header, regions, names and index: {index:.2f}")
    print(f"  total {8 * m['size'] / N:.2f} against {bound:.2f} ({8 * m['size'] / N - bound:.2f} lost)")


if __name__ == "__main__":
    main()
