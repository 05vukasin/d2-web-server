# How close `citizens.bin` is to its information bound

`data/citizens.bin` holds 8,104,195 made-up citizens in 24,813,360 bytes, 3 bytes per person
(layout `GRD2`, described at the top of `src/citizens.rs`). This document asks how small the file
could possibly be, answers with a number (20.357 MB), and shows where the remaining 4.5 MB go.
Every number below is printed by `test/citizens_bound.py` from the real file.

## 1. The question

The server asks the file one thing: given a JMBG, what are this person's first and last name, if
the person exists at all?

A JMBG has 13 digits, `DDMMYYY RR BBB K`:

- `DDMMYYY`: the day of birth. In the file, it is which day block the person is in. There are
  17,167 days, from 1962-01-01 to 2008-12-31.
- `RR`: the region of birth. 25 regions occur in the file.
- `BBB`: a serial number, 0 to 999, among the people born on that day in that region. Below 500
  is male, 500 and above female, so **the sex is not extra information**: it follows from `BBB`.
- `K`: a control digit computed from the other twelve, so it **carries no information** at all.

So the information the file must hold is: for every day and region, *which* of the 1,000 serial
numbers are taken, and for every taken number, a first name (from 105 male or 104 female names)
and a last name (from 144).

## 2. The bound, step by step

### Entropy in one paragraph

If something takes one of `k` values with probabilities `p1 .. pk`, the average number of yes/no
questions (bits) needed to say which one it was is at least the **entropy**
`H = -sum(pi * log2(pi))`. With `k` equally likely values that is `log2 k`; with uneven
probabilities it is less, because the common values can get short codes and the rare ones long
codes. A yes/no event with probability `q` has entropy `H2(q) = -q*log2(q) - (1-q)*log2(1-q)`.

### Part 1: which JMBGs exist

A serial number "looks like" 10 bits (`2^10 = 1024 >= 1000`). But in a region where only 16 of
the 1,000 numbers are taken on a given day, most of those 10 bits are predictable.

**Worked example.** Take a region where each serial number is taken with probability
`q = 0.016`, independently. Then the 1,000 yes/no answers of one day carry
`1000 * H2(0.016) = 118.35` bits, and on average 16 people are born that day, so each person
costs **7.40 bits**, not 10. The denser the region, the cheaper each person gets:

| People per 1,000 serial numbers | Bits per day | Bits per person |
|---|---|---|
| 16 | 118.35 | 7.40 |
| 24 | 163.35 | 6.81 |
| 32 | 204.32 | 6.39 |
| 64 | 343.12 | 5.36 |

In the file the rate goes from 15.92 to 64.05 people per region per day; region 71 (Belgrade) is
the densest, so its people are the cheapest.

The script counts the information in two independent ways, which must agree:

- **(a) Model.** Region `r` has `q_r = (people in region r) / (D * 1000)`, with `D` = 17,167 days.
  Every region-day carries `1000 * H2(q_r)` bits. Summed over all regions and days and divided by
  the number of people: **7.0218 bits per person**.
- **(b) Counting.** A region-day with `n` people is one of `C(1000, n)` possible sets, so once `n`
  is known it takes `log2 C(1000, n)` bits to say which set: 6.8049 bits per person. Saying `n`
  itself costs, per region, `D` times the entropy of the histogram of its daily counts: 0.2169 bits
  per person. Together **7.0217**, the same as (a) to within 0.0001.

For comparison, without any knowledge of regions (one set of `N` keys among all
`D * 25 * 1000` possible JMBGs) the cost is `log2 C(D*25*1000, N) / N` = 7.1557 bits per person:
knowing that regions differ in density saves 0.13 bits per person.

### Part 2: the names

Names are not equally common, so they cost less than `log2` of their count:

| Names | Entropy `H` | `log2` of the count |
|---|---|---|
| male first names (4,052,305 men) | 6.3161 | `log2 105` = 6.714 |
| female first names (4,051,890 women) | 6.3020 | `log2 104` = 6.700 |
| last names (everybody) | 6.7643 | `log2 144` = 7.170 |

The first name costs the male or the female entropy (the sex is known from the serial number), and
everybody pays the last-name entropy. Averaged over all people: **13.0734 bits per person**.

### The bound

**7.0218 + 13.0734 = 20.0952 bits per person = 20,356,899 bytes = 20.357 MB**
(1 MB = 1,000,000 bytes).

## 3. What the bound means

Shannon's source coding theorem says that no encoding can use, on average, fewer bits than the
entropy of the source it encodes. If citizens were drawn from this distribution, no file format,
however clever, could store them in fewer than 20.357 MB on average.

The calculation rests on assumptions:

- serial numbers are taken independently of each other, with one probability per region;
- the first and the last name are independent of each other and of the serial number, except that
  the first name depends on the sex.

The second assumption is checked. If first and last names were related, coding them separately
would waste bits, and their **mutual information** `H(first) + H(last) - H(first, last)` would be
the waste. For men it measures 0.00268 bits. A finite sample of truly independent names shows a
small positive value anyway, about `(105 - 1) * (144 - 1) / (2 * n_men * ln 2)` = 0.00265 bits.
The two differ by 0.00003 bits: the names are independent, and the bound is not hiding a saving.

## 4. What the bound does not mean

This particular file is the output of a short program (`test/gen_citizens.py`) and a seed. Its
shortest possible description, its Kolmogorov complexity, is therefore a few kilobytes: the
program itself. The bound above does not describe that; it describes the data *as if it were
real*, a sample from a distribution with no hidden seed. Real citizens have no seed, so the bound
is the honest target for a format meant for real data, and a format that exploited the seed would
be cheating. The next part measures the seed-derived variant.

### The zero-byte variant

Every made-up citizen is a pure function of the first 12 digits of the JMBG: three outputs of
SplitMix64 seeded with 2027 decide whether the person exists and which two names they have. The
test module of `src/citizens.rs` restates the generator as `derive(jmbg)`, about thirty lines of
Rust that need **zero bytes** of data on disk. The ignored test `file_matches_the_seed` asks both
the file and `derive` about 100 days spread over the file, every region code from 70 to 97 (70, 90
and 97 have nobody) and every serial number: **2,800,000 lookups, 47,409 people found, 0
disagreements**, on who exists as well as on both names. No other test can check misses on the real
file, because without the generator nobody knows which numbers are supposed to be absent.

The same test times both ways over the same numbers. One run on the development laptop, with the
file in the page cache, printed **1,587 ns** per lookup from the file and **34 ns** from the seed.
Take these as an indication only: they come from a shared laptop, not from a controlled benchmark.

It stays a test and never becomes a way to run the server, for three reasons:

1. It cannot exist for real data. Real citizens are not the output of a function; it works here
   only because the data is synthetic.
2. The assignment asks for a citizens database, and a formula is not one.
3. The file-based reader is what would survive contact with real data, so it is the code worth
   running, explaining and defending. A second path in production would prove nothing about it.

The point for the defence is the difference between two notions of "smallest". Shannon's bound
(20.357 MB, part 2) is about data drawn at random from a source: no encoding can do better on
average for data of this kind. The shortest description of one specific file, its Kolmogorov
complexity, can be far smaller when the file has a short recipe. Ours has one: `test/gen_citizens.py`
is 11,055 bytes (4,993 bytes with `gzip -9`), and that script plus the seed regenerates all
24,813,360 bytes of `citizens.bin`.

## 5. Where the bits go

Every layout below is either a real file or computed exactly: for the computed ones, the script
adds up the code length of every person, rounds every day up to whole bytes and adds `F`, the
71,600 bytes before the first day block (header, region list, name table, index).

| Encoding | Bytes | MB | Bits per person | Times the bound |
|---|---|---|---|---|
| `GRD1`, 5 bytes per person (before #7) | 40,592,540 | 40.593 | 40.071 | 1.994 |
| 4 bytes: region 5, serial 10, first 7, last 8 bits | 32,488,345 | 32.488 | 32.071 | 1.596 |
| **`GRD2`, 3 bytes per person (the file)** | **24,813,360** | **24.813** | **24.494** | **1.219** |
| Bitmap of 1,000 bits per region-day + 14-bit name pair (computed) | 67,907,288 | 67.907 | 67.034 | 3.336 |
| Elias-Fano serial numbers + 14-bit pair (computed) | 22,325,390 | 22.325 | 22.038 | 1.097 |
| Rice-coded gaps + 14-bit pair (computed) | 21,785,807 | 21.786 | 21.506 | 1.070 |
| Rice-coded gaps + Huffman names (computed) | 20,911,400 | 20.911 | 20.643 | 1.027 |
| 10-bit serial + Huffman names (computed) | 23,946,388 | 23.946 | 23.639 | 1.176 |
| `zlib` level 9 over all blocks of the file | 24,641,964 | 24.642 | 24.325 | 1.210 |

Notes on the computed rows:

- **Bitmap**: one bit for each of the 1,000 serial numbers of every region-day. It wastes most of
  its bits on numbers nobody has.
- **Elias-Fano**: a standard way of storing a sorted list of numbers; each serial number is split
  into `l = floor(log2(1000 / n))` low bits stored as they are and a high part stored in unary.
- **Rice-coded gaps**: the distance from one taken serial number to the next, in a code that is
  short for small gaps. One parameter `k` per region, the best of 0 to 9: `k = 3` for region 71,
  `k = 4` for region 80 and `k = 5` for the other 23 regions.
- **Huffman names**: three optimal prefix codes, one per name list, built from the name
  histograms. Code lengths are 3 to 8 bits for first names and 4 to 8 for last names. The code
  tables cost 353 bytes (one length per name).

The file against the bound, in bits per person:

| Part | The file | The bound | Lost |
|---|---|---|---|
| serial number: 10 bits + count bytes 0.42 | 10.42 | 7.02 | 3.40 |
| name pair | 14 | 13.07 | 0.93 |
| header, regions, names and index | 0.07 | 0 | 0.07 |
| **total** | **24.49** | **20.10** | **4.40** |

Most of the gap is the serial number: a fixed 10-bit field cannot exploit the fact that most
serial numbers are not taken.

## 6. Why the 3-byte layout was chosen and the entropy-coded one rejected

A fixed-size record must hold a serial number (1,000 values) and a name pair (105 × 144 values):
`1000 * 105 * 144 = 15,120,000 < 2^24 = 16,777,216`, so three bytes are the smallest whole number
of bytes that fits. Records of equal size need no bit reader and no code tables: the reader takes
three bytes, shifts and divides. That code is short enough to explain line by line at the defence.

Rice-coded gaps plus Huffman names would save a further 3.9 MB of disk (24.813 MB to 20.911 MB),
bringing the file from 21.9 % above the bound to 2.7 % above it. The price is a bit reader, three
code tables and decoding a whole region-day sequentially to find one person. Disk is not what this
server is short of, so the simpler layout wins.

`zlib` at its highest level shrinks the blocks of the 3-byte file only from 24.813 MB to
24.642 MB, under 1 %. The redundancy that remains (uneven name frequencies, sparse serial numbers)
is not the kind of repetition a general-purpose compressor finds; it takes a model of the data,
which is what the entropy calculation is.

## 7. Memory and cost of a lookup

The server keeps only the region list and the name table in memory:
25 region bytes + 2,875 name bytes + 354 name starts × 2 bytes = **3,608 bytes**. The index and the
records stay on disk. A lookup makes **two reads**: two neighbouring index entries (where the day
block starts and ends), then the day block itself, at most 4,096 bytes.

## 8. How to reproduce

```
python3 test/gen_citizens.py        # writes data/citizens.bin, about 10 to 25 seconds
python3 test/citizens_bound.py      # prints the numbers of parts 2 to 7, about 10 seconds
./scripts/dev.sh test file_matches_the_seed -- --ignored --nocapture   # the zero-byte variant
```

The generator is deterministic, so everybody gets the same file, with SHA-256
`f9b369d2f79b48888a06fd31b6740f561d31097efb43096723fd077db79d78cf`, and the same numbers. The
script opens the file read-only and writes nothing; it accepts another path as its argument and
refuses any file that is not `GRD2`.
