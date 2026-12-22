#!/usr/bin/env python3
"""Builds the big database of made-up citizens: citizens.bin and sample.csv.

  python3 test/gen_citizens.py [OUT_DIR]        (OUT_DIR defaults to data/)

The file holds 8,104,195 made-up people born from 1962-01-01 to 2008-12-31 (everyone who is
18 to 65 years old on the first race day, 2027-04-17), in 25 regions, stored in the GRD2 layout
described in src/citizens.rs: 3 bytes per person, 24,813,360 bytes in all.

Every person is a pure function of the first 12 digits of their JMBG and of the constants in
this script: three outputs of the SplitMix64 generator seeded with SEED decide whether a person
with that number exists and what they are called (see splitmix_np and main). Nothing depends on
the date of generation, on numpy's random generator or on the order of generation, so the file
always comes out identical:

  SHA-256 of citizens.bin: f9b369d2f79b48888a06fd31b6740f561d31097efb43096723fd077db79d78cf

sample.csv lists 302 of those people (one every 57 days) to try the app and the tests with.
Generating needs numpy; importing this module (for jmbg(), the constants and the GRD2 writer
functions record(), block() and write_file()) does not.
"""
import hashlib
import struct
import sys
import time
from datetime import date, timedelta
from pathlib import Path

DATA = Path(__file__).resolve().parent.parent / "data"
SEED = 2027
FIRST_DAY = date(1962, 1, 1)
LAST_DAY = date(2008, 12, 31)

MALE = """Marko Nikola Stefan Luka Aleksandar Miloš Nemanja Filip Lazar Petar Jovan Đorđe Dušan Uroš Vuk Ivan Milan
Dragan Zoran Goran Nenad Bojan Vladimir Dejan Darko Igor Srđan Saša Predrag Nebojša Slobodan Miroslav Radovan
Branislav Ljubomir Dragoslav Milorad Tomislav Živorad Radomir Vojislav Milutin Bogdan Ognjen Mihajlo Andrej Pavle
Relja Veljko Strahinja Vukašin Aleksa Matija Mateja Konstantin Vasilije Dimitrije Teodor Viktor David Danilo
Andrija Novak Rastko Uglješa Lav Vanja Sava Kosta Jakov Damjan Boris Vladan Zlatko Radoslav Milenko Časlav
Dalibor Aleksej Ilija Stevan Todor Blagoje Velimir Svetozar Ratko Momčilo Borislav Duško Živko Rade Mirko Janko
Stanko Zdravko Nedeljko Radiša Miodrag Dobrivoje Živojin Obrad Bratislav Tihomir Gradimir Vidoje""".split()

FEMALE = """Ana Milica Jelena Jovana Marija Teodora Sara Katarina Ivana Tamara Nina Mina Sofija Dragana Anja Maja
Marina Snežana Tijana Kristina Aleksandra Ivona Nataša Vesna Biljana Lena Dunja Una Tara Isidora Emilija Nevena
Sanja Tanja Gordana Ljiljana Slavica Mirjana Zorica Svetlana Radmila Milena Danijela Sandra Suzana Violeta Jasmina
Olivera Verica Ružica Dušanka Milanka Stanislava Bojana Dajana Andrea Nikolina Nađa Petra Hana Iva Lana Mila
Kalina Staša Vanja Višnja Jana Tea Lara Helena Irina Ksenija Anđela Anastasija Angelina Kosara Simona Sonja
Tatjana Vera Nada Ljubica Zorana Dragica Branka Jadranka Smiljana Stana Rada Miroslava Slađana Vukica Zlata
Desanka Leposava Jelica Milka Olga Ivanka Darinka Kosovka Radojka Živka""".split()

LAST = """Jovanović Petrović Nikolić Marković Đorđević Stojanović Ilić Stanković Pavlović Milošević Popović Simić
Ristić Kostić Tomić Živković Lazić Mitrović Vasić Obradović Savić Kovačević Radović Perić Antić Đukić Jakovljević
Todorović Milenković Pešić Janković Stevanović Mladenović Lukić Bogdanović Vuković Krstić Cvetković Filipović
Rakić Trajković Gajić Zdravković Nedeljković Urošević Blagojević Stanojević Maksimović Dimitrijević Grujić Babić
Jevtić Milovanović Tasić Aleksić Arsić Božić Vučković Vukić Golubović Grbić Dakić Damjanović Dragić Đokić Đurić
Erić Živanović Zarić Ivanović Jović Jokić Knežević Kojić Lalić Lazarević Matić Mihajlović Milić Miletić
Milinković Miljković Milosavljević Mijatović Nešić Novaković Ognjenović Pantić Paunović Pejić Radić Radovanović
Radosavljević Rajković Ranković Simonović Spasić Stefanović Stošić Tadić Terzić Timotijević Tošić Trifunović
Ćirić Ćosić Šarić Šević Avramović Bajić Bjelić Bošković Veljković Veselinović Vidović Vujić Gavrilović Glišić
Davidović Dinić Živić Zorić Jeremić Karić Lekić Ljubić Mandić Marinković Marjanović Mirković Mišić Nenadović
Ninković Pajić Prodanović Radulović Rašić Sekulić Stamenković Subotić Tešić Ćurčić Cvijić Čolić""".split()

# Regions of birth, ascending (71 is Belgrade).
REGIONS = list(range(71, 80)) + list(range(80, 90)) + list(range(91, 97))
# How many people exist per 1,000 serial numbers of a region and day.
RATE = {r: 16 for r in REGIONS}
RATE[71] = 64
RATE[80] = 32
RATE[73] = 24

# Weights of the JMBG control digit, one per digit of the first 12.
WEIGHTS = (7, 6, 5, 4, 3, 2, 7, 6, 5, 4, 3, 2)
MASK = 2**64 - 1


def splitmix(n, seed=SEED):
    """Output number n (counting from 1) of SplitMix64 seeded with `seed`, in plain Python.

    The state of SplitMix64 is a counter that grows by a constant, so output n is computed
    directly from n. The generator below (splitmix_np) is the same function on numpy arrays.
    """
    z = (seed + n * 0x9E3779B97F4A7C15) & MASK
    z = ((z ^ (z >> 30)) * 0xBF58476D1CE4E5B9) & MASK
    z = ((z ^ (z >> 27)) * 0x94D049BB133111EB) & MASK
    return z ^ (z >> 31)


def epoch_days(d):
    return d.toordinal() - date(1970, 1, 1).toordinal()


def jmbg(d, region, serial):
    """The 13-digit JMBG of a person born on day d: the 12 digits plus the control digit."""
    base = f"{d.day:02d}{d.month:02d}{d.year % 1000:03d}{region}{serial:03d}"
    k = 11 - sum(int(c) * w for c, w in zip(base, WEIGHTS)) % 11
    return base + str(0 if k > 9 else k)


def record(serial, first, last, n_last):
    """One person as a 24-bit number: serial number on top, the pair of names below."""
    return serial << 14 | (first * n_last + last)


def block(counts, values):
    """One day: a count byte per region, then 3 bytes per person, most significant byte first."""
    return bytes(counts) + b"".join(v.to_bytes(3, "big") for v in values)


def write_file(path, base_day, regions, male, female, last, blocks):
    """Writes a GRD2 file. `blocks` holds one bytes object per day, in day order.

    Layout (the reference is the doc comment of src/citizens.rs): a 28-byte header, the region
    codes, the name table, the index of day blocks, the day blocks.
    """
    n_people = sum((len(b) - len(regions)) // 3 for b in blocks)
    names = "".join(name + "\n" for name in male + female + last).encode()
    # The pair of names must fit in the 14 low bits of a record.
    assert max(len(male), len(female)) * len(last) <= 1 << 14
    assert 0 < len(regions) <= 255 and list(regions) == sorted(regions)
    assert len(names) <= 65535
    index, at = [], 0
    for b in blocks:
        # bytes(counts) already refused a count above 255; the reader takes blocks up to 4 KiB.
        assert len(regions) <= len(b) <= 4096 and (len(b) - len(regions)) % 3 == 0
        index.append(at)
        at += len(b)
    index.append(at)  # the total size of all blocks

    header = b"GRD2" + struct.pack("<iIIHHHBBI", base_day, len(blocks), n_people, len(male),
                                   len(female), len(last), len(regions), 0, len(names))
    with open(path, "wb") as f:
        f.write(header)
        f.write(bytes(regions))
        f.write(names)
        f.write(struct.pack(f"<{len(index)}I", *index))
        f.writelines(blocks)


def main():
    # numpy is needed only here, so that other scripts can import jmbg() without it.
    import numpy as np

    out = Path(sys.argv[1]) if len(sys.argv) > 1 else DATA
    out.mkdir(parents=True, exist_ok=True)
    t0 = time.time()

    # Every constant is a np.uint64: mixing a bare Python int with uint64 can turn the result
    # into float64 on older numpy and lose the low bits. uint64 products wrap modulo 2^64,
    # which is exactly what SplitMix64 needs.
    U = np.uint64

    def splitmix_np(n):
        z = U(SEED) + n * U(0x9E3779B97F4A7C15)
        z = (z ^ (z >> U(30))) * U(0xBF58476D1CE4E5B9)
        z = (z ^ (z >> U(27))) * U(0x94D049BB133111EB)
        return z ^ (z >> U(31))

    # All 25,000 (region, serial) pairs of one day, regions ascending, serials ascending:
    # the order of the records in the file.
    reg = np.repeat(np.array(REGIONS, dtype=np.uint64), 1000)
    slot = np.repeat(np.arange(len(REGIONS)), 1000)  # position of the region in REGIONS
    ser = np.tile(np.arange(1000, dtype=np.uint64), len(REGIONS))
    rate = np.repeat(np.array([RATE[r] for r in REGIONS], dtype=np.uint64), 1000)
    tail = reg * U(1000) + ser
    n_first = np.where(ser < 500, len(MALE), len(FEMALE)).astype(np.uint64)  # serial < 500: male

    n_days = (LAST_DAY - FIRST_DAY).days + 1
    blocks, sample, total = [], [], 0

    for i in range(n_days):
        d = FIRST_DAY + timedelta(days=i)
        # p = DDMMYYYRRBBB as a number; each person uses outputs 4p+1, 4p+2 and 4p+3.
        p4 = (U(d.day * 100000 + d.month * 1000 + d.year % 1000) * U(100000) + tail) * U(4)
        # (u * 1000) >> 32 turns a uniform 32-bit number into 0..999 without division.
        exists = (((splitmix_np(p4 + U(1)) >> U(32)) * U(1000)) >> U(32)) < rate
        pe = p4[exists]
        u1 = splitmix_np(pe + U(2)) >> U(32)
        u2 = splitmix_np(pe + U(3)) >> U(32)
        # (u*u) >> 32 is the square of a uniform fraction: names at the start of a list are
        # more common, as in real life.
        first = (((u1 * u1) >> U(32)) * n_first[exists]) >> U(32)
        last = (((u2 * u2) >> U(32)) * U(len(LAST))) >> U(32)
        regions, serials = reg[exists], ser[exists]
        # record() on whole arrays: serial number on top, the pair of names below.
        values = (serials << U(14)) | (first * U(len(LAST)) + last)
        blocks.append(block(np.bincount(slot[exists], minlength=len(REGIONS)).tolist(),
                            values.tolist()))
        n = len(values)
        total += n

        if i % 57 == 0:  # 302 people for the sample
            j = (i * 7919) % n
            s = int(serials[j])
            names = MALE if s < 500 else FEMALE
            sample.append((jmbg(d, int(regions[j]), s), names[int(first[j])], LAST[int(last[j])]))

    write_file(out / "citizens.bin", epoch_days(FIRST_DAY), REGIONS, MALE, FEMALE, LAST, blocks)

    with open(out / "sample.csv", "w", encoding="utf-8") as f:
        f.write("jmbg,first_name,last_name\n")
        f.writelines(f"{j},{a},{b}\n" for j, a, b in sample)

    content = (out / "citizens.bin").read_bytes()
    size = len(content)
    print(f"Citizens: {total:,}")
    print(f"Born from {FIRST_DAY} to {LAST_DAY} ({n_days} days, "
          f"{total / n_days / len(REGIONS):.1f} per region per day)")
    print(f"citizens.bin: {size:,} bytes, {size / 1e6:.1f} MB ({size * 8 / total:.1f} bits per person)")
    print(f"SHA-256: {hashlib.sha256(content).hexdigest()}")
    print(f"sample.csv: {len(sample)} people to try the app with")
    print(f"Took: {time.time() - t0:.1f} s")


if __name__ == "__main__":
    main()
