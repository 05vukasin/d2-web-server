#!/usr/bin/env python3
"""Builds the big database of made-up citizens once: data/citizens.bin (+ data/sample.csv).

  python3 test/gen_citizens.py

Every day, in every region, a random number of people is born (19 on average).
It covers everyone who is between 18 and 65 years old today. The file layout is described
in src/citizens.rs. The same seed always produces the same file. Needs numpy.
"""
import struct
import time
from datetime import date
from pathlib import Path

import numpy as np

DATA = Path(__file__).resolve().parent.parent / "data"
MEAN_PER_REGION = 19
SEED = 2027

MALE = """Marko Nikola Stefan Luka Aleksandar Miloš Nemanja Filip Lazar Petar Jovan Đorđe Dušan Uroš Vuk Ivan Milan
Dragan Zoran Goran Nenad Bojan Vladimir Dejan Darko Igor Srđan Saša Predrag Nebojša Slobodan Miroslav Radovan
Branislav Ljubomir Dragoslav Milorad Tomislav Živorad Radomir Vojislav Milutin Bogdan Ognjen Mihajlo Andrej Pavle
Relja Veljko Strahinja Vukašin Aleksa Matija Mateja Konstantin Vasilije Dimitrije Teodor Viktor David Danilo
Andrija Novak Rastko Uglješa Lav Vanja Sava Kosta Jakov Damjan Boris Vladan Zlatko Radoslav Milenko Časlav
Dalibor Aleksej Ilija Stevan Todor Blagoje Velimir Svetozar Ratko Momčilo Borislav Dušко Živko Rade Mirko Janko
Stanko Zdravko Nedeljko Radiša Miodrag Dobrivoje Živojin Obrad Bratislav Tihomir Gradimir Vidoje""".replace("Dušко", "Duško").split()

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

# Regions of birth and how "large" they are (71 is Belgrade).
REGIONS = {r: 1.0 for r in list(range(71, 80)) + list(range(80, 90)) + list(range(91, 97))}
REGIONS[71] = 4.0
REGIONS[80] = 2.0
REGIONS[73] = 1.5

WEIGHTS = np.array([7, 6, 5, 4, 3, 2, 7, 6, 5, 4, 3, 2])


def epoch_days(d):
    return d.toordinal() - date(1970, 1, 1).toordinal()


def jmbg(d, region, serial):
    base = f"{d.day:02d}{d.month:02d}{d.year % 1000:03d}{region}{serial:03d}"
    k = 11 - int((np.array(list(base), dtype=int) * WEIGHTS).sum()) % 11
    return base + str(0 if k > 9 else k)


def main():
    assert len(MALE) <= 512 and len(FEMALE) <= 512 and len(LAST) <= 8192
    t0 = time.time()
    rng = np.random.default_rng(SEED)
    today = date.today()
    first_day = date(today.year - 65, today.month, today.day).toordinal() + 1   # the oldest: 65 years
    last_day = date(today.year - 18, today.month, today.day).toordinal()        # the youngest: exactly 18
    n_days = last_day - first_day + 1

    regions = sorted(REGIONS)
    scale = MEAN_PER_REGION * len(regions) / sum(REGIONS.values())
    index = np.zeros(n_days + 1, dtype="<u4")
    chunks, sample, total = [], [], 0

    for i in range(n_days):
        day_keys, day_serials = [], []
        for r in regions:
            mean = scale * REGIONS[r]
            n = int(rng.integers(round(mean * 0.5), round(mean * 1.5) + 1))
            serials = np.sort(rng.choice(1000, size=n, replace=False))
            day_keys.append(((r - 70) << 10) | serials)
            day_serials.append(serials)
        keys = np.concatenate(day_keys).astype(np.uint64)
        serials = np.concatenate(day_serials)
        n = len(keys)
        # Common names are more common: squaring a uniform number pushes the choice toward the start of the list.
        u = rng.random(n) ** 2
        first = np.where(serials < 500, (u * len(MALE)).astype(np.uint64), (u * len(FEMALE)).astype(np.uint64))
        last = ((rng.random(n) ** 2) * len(LAST)).astype(np.uint64)
        chunks.append((keys << np.uint64(22)) | (first << np.uint64(13)) | last)
        total += n
        index[i + 1] = total

        if i % 57 == 0:  # about 300 people for the sample
            j = int(rng.integers(n))
            k, s = int(keys[j]), int(serials[j])
            d = date.fromordinal(first_day + i)
            names = MALE if s < 500 else FEMALE
            sample.append((jmbg(d, (k >> 10) + 70, s), names[int(first[j])], LAST[int(last[j])]))

    records = np.concatenate(chunks).astype(">u8").view(np.uint8).reshape(-1, 8)[:, 3:]

    with open(DATA / "citizens.bin", "wb") as f:
        f.write(b"GRD1")
        f.write(struct.pack("<iI", first_day - date(1970, 1, 1).toordinal(), n_days))
        f.write(struct.pack("<HHH", len(MALE), len(FEMALE), len(LAST)))
        for names in (MALE, FEMALE, LAST):
            for name in names:
                b = name.encode()
                f.write(bytes([len(b)]) + b)
        f.write(index.tobytes())
        f.write(records.tobytes())

    with open(DATA / "sample.csv", "w", encoding="utf-8") as f:
        f.write("jmbg,first_name,last_name\n")
        f.writelines(f"{j},{a},{b}\n" for j, a, b in sample)

    size = (DATA / "citizens.bin").stat().st_size
    print(f"Citizens: {total:,}")
    print(f"Born from {date.fromordinal(first_day)} to {date.fromordinal(last_day)} ({n_days} days, "
          f"{total / n_days / len(regions):.1f} per region per day)")
    print(f"citizens.bin: {size / 1e6:.1f} MB ({size * 8 / total:.1f} bits per person)")
    print(f"sample.csv: {len(sample)} people to try the app with")
    print(f"Took: {time.time() - t0:.1f} s")


if __name__ == "__main__":
    main()
