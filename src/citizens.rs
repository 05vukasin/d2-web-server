//! The citizens database: JMBG -> (first name, last name).
//!
//! Two sources:
//! - `citizens.csv`: a small list of people added by hand, held entirely in memory
//! - `citizens.bin`: millions of citizens at 3 bytes per person, read from disk on demand
//!
//! # Layout of `citizens.bin`, version 2 (`GRD2`)
//!
//! This comment is the reference for the format; `test/gen_citizens.py` writes it.
//! Integers in the header and the index are little-endian. Records are big-endian, so that
//! byte order equals numeric order.
//!
//! | Offset           | Size              | Field                                              |
//! |------------------|-------------------|----------------------------------------------------|
//! | 0                | 3                 | magic: the ASCII letters `GRD` (what kind of file) |
//! | 3                | 1                 | version: the ASCII digit `2` (which layout)        |
//! | 4                | 4                 | `base_day`, signed: days from 1970-01-01 to the first day in the file (-2922 for 1962-01-01) |
//! | 8                | 4                 | `n_days`                                           |
//! | 12               | 4                 | `n_people`                                         |
//! | 16               | 2                 | `n_male`: number of male first names               |
//! | 18               | 2                 | `n_female`                                         |
//! | 20               | 2                 | `n_last`                                           |
//! | 22               | 1                 | `n_regions`                                        |
//! | 23               | 1                 | reserved, 0                                        |
//! | 24               | 4                 | `names_len`: size of the name table in bytes       |
//! | 28               | `n_regions`       | the region codes that occur, ascending, one byte each (71, 72, ... 96) |
//! | 28 + `n_regions` | `names_len`       | name table: every name in UTF-8 followed by a line feed; male first names, then female ones, then last names |
//! | `index_at`       | 4 * (`n_days`+1)  | index: entry `d` is the offset of day `d`'s block from `blocks_at`; the last entry is the total size of all blocks |
//! | `blocks_at`      |                   | one block per day                                  |
//!
//! `index_at = 28 + n_regions + names_len`, `blocks_at = index_at + 4 * (n_days + 1)`.
//!
//! A day block is `n_regions` count bytes (how many people were born that day in each region,
//! in the order of the region list), then 3 bytes per person, ordered by region and, inside a
//! region, by serial number.
//!
//! A record is the 24-bit number `serial << 14 | (first * n_last + last)`, most significant
//! byte first. `serial` is the `BBB` of the JMBG (0 to 999, 10 bits). `first` indexes the male
//! names when `serial < 500` and the female names otherwise. The two names are one number in
//! mixed radix: `first * n_last + last` is below 105 * 144 = 15,120, which fits in 14 bits,
//! whereas two separate bit fields would need 7 + 8 = 15.
//!
//! Not stored, because it can be derived: the day (it is the block), the region (it is the
//! position, given the count bytes), the sex (it follows from the serial number) and the
//! control digit (it is computed).
//!
//! Limits the generator asserts and the reader checks: `max(n_male, n_female) * n_last <=
//! 16384`; at most 255 people per region per day; a day block is at most 4,096 bytes;
//! `names_len <= 65535`.
//!
//! Only the region list and the name table stay in memory (3.6 KB for the real file). The
//! index stays on disk: a lookup reads two neighbouring index entries, then one day block.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufRead, BufReader};
use std::os::unix::fs::FileExt;
use std::path::Path;

use crate::{date, jmbg};

const MAGIC: &[u8; 3] = b"GRD";
const VERSION: u8 = b'2';
const HEADER: usize = 28;
const RECORD: usize = 3;
/// The largest day block the reader accepts. The generator never writes a larger one.
const BLOCK_MAX: usize = 4096;

struct Big {
    file: File,
    base_day: i64,
    n_days: usize,
    n_people: usize,
    /// Region code of every count byte in a day block.
    regions: Vec<u8>,
    /// The name table as stored: every name followed by '\n'.
    names: String,
    /// Where each name starts in `names`, plus one final entry equal to `names.len()`.
    starts: Vec<u16>,
    n_male: usize,
    n_female: usize,
    n_last: usize,
    index_at: u64,
    blocks_at: u64,
}

pub struct Citizens {
    extra: HashMap<String, (String, String)>,
    big: Option<Big>,
}

impl Citizens {
    pub fn open(dir: &Path) -> io::Result<Citizens> {
        let mut extra = HashMap::new();
        if let Ok(file) = File::open(dir.join("citizens.csv")) {
            for line in BufReader::new(file).lines().skip(1) {
                let line = line?;
                let f: Vec<&str> = line.split(',').collect();
                if f.len() == 3 {
                    extra.insert(f[0].to_string(), (f[1].to_string(), f[2].to_string()));
                }
            }
        }
        let big = match File::open(dir.join("citizens.bin")) {
            Ok(file) => Some(Big::open(file)?),
            Err(_) => None,
        };
        Ok(Citizens { extra, big })
    }

    /// (added by hand, in the big file)
    pub fn counts(&self) -> (usize, usize) {
        (self.extra.len(), self.big.as_ref().map_or(0, |b| b.n_people))
    }

    /// The small hand-made list wins over the big file.
    pub fn lookup(&self, jmbg: &str) -> Option<(String, String)> {
        if let Some((first, last)) = self.extra.get(jmbg) {
            return Some((first.clone(), last.clone()));
        }
        self.big.as_ref()?.lookup(jmbg)
    }
}

impl Big {
    /// Reads the header, the region list and the name table, and checks that the file is a
    /// complete version-2 file. Any error here stops the server (see `Citizens::open`).
    fn open(file: File) -> io::Result<Big> {
        let damaged = |why: &str| bad(format!("damaged ({})", why));

        // 1. The header.
        let mut h = [0u8; HEADER];
        file.read_exact_at(&mut h, 0).map_err(|_| damaged("shorter than its header"))?;
        if &h[0..3] != MAGIC {
            return Err(bad("not a citizens file".to_string()));
        }
        if h[3] != VERSION {
            return Err(bad(format!(
                "format version {}, but this server reads version 2. Rebuild it with: python3 test/gen_citizens.py",
                h[3].escape_ascii()
            )));
        }
        let u16_at = |i: usize| u16::from_le_bytes([h[i], h[i + 1]]) as usize;
        let u32_at = |i: usize| u32::from_le_bytes([h[i], h[i + 1], h[i + 2], h[i + 3]]);
        // base_day is negative for days before 1970: decode as i32, then widen.
        let base_day = u32_at(4) as i32 as i64;
        let n_days = u32_at(8) as usize;
        let n_people = u32_at(12) as usize;
        let (n_male, n_female, n_last) = (u16_at(16), u16_at(18), u16_at(20));
        let n_regions = h[22] as usize;
        let names_len = u32_at(24) as usize;
        if n_last == 0 || n_male.max(n_female) * n_last > 1 << 14 {
            return Err(damaged("too many names for 14 bits"));
        }
        if n_regions == 0 || names_len > 65535 {
            return Err(damaged("header out of range"));
        }

        // 2. The region list and the name table, in one read.
        let mut buf = vec![0u8; n_regions + names_len];
        file.read_exact_at(&mut buf, HEADER as u64).map_err(|_| damaged("cut short"))?;
        let names = String::from_utf8(buf.split_off(n_regions)).map_err(|_| damaged("a name is not UTF-8"))?;
        let regions = buf;

        // 3. Where every name starts. names_len <= 65535, so every start fits in a u16.
        let mut starts = vec![0u16];
        for (i, c) in names.bytes().enumerate() {
            if c == b'\n' {
                starts.push((i + 1) as u16);
            }
        }
        if !names.ends_with('\n') || starts.len() != n_male + n_female + n_last + 1 {
            return Err(damaged("wrong number of names"));
        }

        // 4. The file must end exactly where the index says the last block ends.
        let index_at = (HEADER + n_regions + names_len) as u64;
        let blocks_at = index_at + 4 * (n_days as u64 + 1);
        let mut e = [0u8; 4];
        file.read_exact_at(&mut e, index_at + 4 * n_days as u64).map_err(|_| damaged("cut short"))?;
        if file.metadata()?.len() != blocks_at + u32::from_le_bytes(e) as u64 {
            return Err(damaged("wrong size"));
        }

        Ok(Big {
            file,
            base_day,
            n_days,
            n_people,
            regions,
            names,
            starts,
            n_male,
            n_female,
            n_last,
            index_at,
            blocks_at,
        })
    }

    /// Name number `i`: male first names first, then female ones, then last names.
    /// `i` is always checked against the counts by the caller, and `starts` was built from
    /// `names` itself, so the slice is in range. Slicing just before a line feed is always a
    /// character boundary: 0x0A never occurs inside a multi-byte UTF-8 character.
    fn name(&self, i: usize) -> &str {
        &self.names[self.starts[i] as usize..self.starts[i + 1] as usize - 1]
    }

    /// Two positional reads: two neighbouring index entries, then one day block into a buffer
    /// on the stack. The only heap allocations are the two returned strings.
    fn lookup(&self, jmbg: &str) -> Option<(String, String)> {
        let (y, m, d) = jmbg::birth_date(jmbg)?; // also guarantees 13 ASCII digits
        let day = usize::try_from(date::days_from_civil(y, m, d) - self.base_day).ok()?;
        if day >= self.n_days {
            return None;
        }
        let b = jmbg.as_bytes();
        let region = (b[7] - b'0') * 10 + (b[8] - b'0');
        let serial = (b[9] - b'0') as u32 * 100 + (b[10] - b'0') as u32 * 10 + (b[11] - b'0') as u32;
        let slot = self.regions.iter().position(|&r| r == region)?;

        // Read 1: where this day's block starts and ends.
        let mut e = [0u8; 8];
        if self.file.read_exact_at(&mut e, self.index_at + 4 * day as u64).is_err() {
            return damaged_block();
        }
        let start = u32::from_le_bytes([e[0], e[1], e[2], e[3]]) as usize;
        let end = u32::from_le_bytes([e[4], e[5], e[6], e[7]]) as usize;
        let len = match end.checked_sub(start) {
            Some(len) if len >= self.regions.len() && len <= BLOCK_MAX => len,
            _ => return damaged_block(),
        };

        // Read 2: the whole block, into a buffer on the stack (fine for any thread stack of
        // 64 KB or more).
        let mut buf = [0u8; BLOCK_MAX];
        let block = &mut buf[..len];
        if self.file.read_exact_at(block, self.blocks_at + start as u64).is_err() {
            return damaged_block();
        }

        // The count bytes say how many records to skip and how many belong to this region.
        let before: usize = block[..slot].iter().map(|&c| c as usize).sum();
        let n = block[slot] as usize;
        let from = self.regions.len() + before * RECORD;
        let records = match block.get(from..from + n * RECORD) {
            Some(r) => r,
            None => return damaged_block(), // the counts point past the end of the block
        };

        // A region holds 16 people a day on average: a linear scan with early exit is enough.
        for r in records.chunks_exact(RECORD) {
            let v = (r[0] as u32) << 16 | (r[1] as u32) << 8 | r[2] as u32;
            if v >> 14 == serial {
                let pair = (v & 0x3FFF) as usize;
                let (first, last) = (pair / self.n_last, pair % self.n_last);
                // Serial numbers below 500 are male, the rest female.
                let first = if serial < 500 {
                    if first >= self.n_male {
                        return damaged_block();
                    }
                    first
                } else {
                    if first >= self.n_female {
                        return damaged_block();
                    }
                    self.n_male + first
                };
                let last = self.n_male + self.n_female + last;
                return Some((self.name(first).to_string(), self.name(last).to_string()));
            }
            if v >> 14 > serial {
                break; // records are sorted by serial number
            }
        }
        None
    }
}

/// An error that stops the server, with a message that starts with the file name.
fn bad(what: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("citizens.bin: {}", what))
}

/// An inconsistent block found during a lookup is a miss, never a panic. The line says
/// nothing about the person (privacy: no JMBG, no date).
fn damaged_block() -> Option<(String, String)> {
    eprintln!("citizens.bin: damaged block");
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One record, as `test/gen_citizens.py` writes it.
    fn pack(serial: u32, pair: u32) -> [u8; RECORD] {
        let b = (serial << 14 | pair).to_be_bytes();
        [b[1], b[2], b[3]]
    }

    /// A fresh folder for one test, removed by the test at its end.
    fn folder(test: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("citizens-{}-{}", std::process::id(), test));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Writes a one-person citizens.csv and a two-day citizens.bin (see the table in issue #7).
    fn tiny_file(dir: &Path) {
        std::fs::write(dir.join("citizens.csv"), "jmbg,first_name,last_name\n0101990715557,Ana,Petrović\n").unwrap();
        let regions = [71u8, 72];
        let names = "Marko\nStefan\nAna\nŽivka\nJović\nČolić\nMitrović\n";
        // pair = first * n_last + last, with n_last = 3.
        let mut day0 = vec![2u8, 1]; // two people in region 71, one in 72
        day0.extend(pack(10, 1 * 3 + 2)); // Stefan Mitrović
        day0.extend(pack(555, 1 * 3 + 0)); // Živka Jović
        day0.extend(pack(3, 0 * 3 + 1)); // Marko Čolić
        let mut day1 = vec![0u8, 1];
        day1.extend(pack(999, 1 * 3 + 2)); // Živka Mitrović
        let mut f = b"GRD2".to_vec();
        f.extend(7305i32.to_le_bytes()); // 1990-01-01
        f.extend(2u32.to_le_bytes()); // n_days
        f.extend(4u32.to_le_bytes()); // n_people
        for n in [2u16, 2, 3] {
            f.extend(n.to_le_bytes());
        }
        f.extend([regions.len() as u8, 0]);
        f.extend((names.len() as u32).to_le_bytes());
        f.extend(regions);
        f.extend(names.as_bytes());
        for at in [0, day0.len(), day0.len() + day1.len()] {
            f.extend((at as u32).to_le_bytes());
        }
        f.extend(day0);
        f.extend(day1);
        std::fs::write(dir.join("citizens.bin"), f).unwrap();
    }

    fn names(first: &str, last: &str) -> Option<(String, String)> {
        Some((first.to_string(), last.to_string()))
    }

    /// Opening must fail; returns the error text.
    fn open_error(dir: &Path) -> String {
        match Citizens::open(dir) {
            Ok(_) => panic!("opened a bad file"),
            Err(e) => e.to_string(),
        }
    }

    #[test]
    fn record_round_trip() {
        assert_eq!(pack(4, 300), [0x01, 0x01, 0x2C]);
        assert_eq!(pack(999, 104 * 144 + 143), [0xF9, 0xFB, 0x0F]);
        // Byte order follows serial order.
        assert!(pack(4, 0x3FFF) < pack(5, 0));
        assert!(pack(499, 0x3FFF) < pack(500, 0));
    }

    #[test]
    fn finds_everyone_in_a_tiny_file() {
        let dir = folder("finds");
        tiny_file(&dir);
        let c = Citizens::open(&dir).unwrap();
        assert_eq!(c.counts(), (1, 4));
        assert_eq!(c.lookup("0101990710105"), names("Stefan", "Mitrović"));
        assert_eq!(c.lookup("0101990720038"), names("Marko", "Čolić"));
        assert_eq!(c.lookup("0201990729994"), names("Živka", "Mitrović"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn misses_are_none() {
        let dir = folder("misses");
        tiny_file(&dir);
        let c = Citizens::open(&dir).unwrap();
        let present = ["0101990710105", "0101990715557", "0101990720038", "0201990729994"];
        for dm in ["0101", "0201"] {
            for region in 70..=73 {
                for serial in 0..1000 {
                    let base = format!("{}990{}{:03}", dm, region, serial);
                    let digits: Vec<u32> = base.bytes().map(|c| (c - b'0') as u32).collect();
                    let j = format!("{}{}", base, jmbg::control_digit(&digits));
                    if !present.contains(&j.as_str()) {
                        assert_eq!(c.lookup(&j), None, "{}", j);
                    }
                }
            }
        }
        assert_eq!(c.lookup("0301990710104"), None); // the day after the last one
        assert_eq!(c.lookup("3112989710102"), None); // the day before the first one
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn csv_wins_over_the_big_file() {
        let dir = folder("csv_wins");
        tiny_file(&dir);
        let c = Citizens::open(&dir).unwrap();
        assert_eq!(c.lookup("0101990715557"), names("Ana", "Petrović"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn works_without_the_big_file() {
        let dir = folder("no_big");
        tiny_file(&dir);
        std::fs::remove_file(dir.join("citizens.bin")).unwrap();
        let c = Citizens::open(&dir).unwrap();
        assert_eq!(c.counts(), (1, 0));
        assert_eq!(c.lookup("0101990715557"), names("Ana", "Petrović"));
        assert_eq!(c.lookup("0101990710105"), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn rejects_another_version() {
        let dir = folder("version");
        tiny_file(&dir);
        let mut f = std::fs::read(dir.join("citizens.bin")).unwrap();
        f[3] = b'1';
        std::fs::write(dir.join("citizens.bin"), f).unwrap();
        let e = open_error(&dir);
        assert!(e.contains("format version 1") && e.contains("gen_citizens.py"), "{}", e);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn rejects_a_foreign_file() {
        let dir = folder("foreign");
        tiny_file(&dir);
        let mut f = std::fs::read(dir.join("citizens.bin")).unwrap();
        f[..4].copy_from_slice(b"XXXX");
        std::fs::write(dir.join("citizens.bin"), f).unwrap();
        assert!(open_error(&dir).contains("not a citizens file"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn rejects_a_truncated_file() {
        let dir = folder("truncated");
        tiny_file(&dir);
        let mut f = std::fs::read(dir.join("citizens.bin")).unwrap();
        f.pop();
        std::fs::write(dir.join("citizens.bin"), f).unwrap();
        assert!(open_error(&dir).contains("damaged"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn damaged_index_is_a_miss_not_a_crash() {
        let dir = folder("damaged_index");
        tiny_file(&dir);
        let mut f = std::fs::read(dir.join("citizens.bin")).unwrap();
        // The index starts after the header, 2 region bytes and the name table.
        let index_at = HEADER + 2 + u32::from_le_bytes([f[24], f[25], f[26], f[27]]) as usize;
        for k in 0..4 {
            f.swap(index_at + k, index_at + 4 + k);
        }
        std::fs::write(dir.join("citizens.bin"), f).unwrap();
        let c = Citizens::open(&dir).unwrap(); // the last entry, and so the size check, is intact
        assert_eq!(c.lookup("0101990710105"), None);
        assert_eq!(c.lookup("0101990720038"), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A measurement on the real file: ./scripts/dev.sh test lookup_speed -- --ignored --nocapture
    #[test]
    #[ignore]
    fn lookup_speed() {
        let c = Citizens::open(Path::new("data")).unwrap();
        let sample: Vec<Vec<String>> = std::fs::read_to_string("data/sample.csv")
            .unwrap()
            .lines()
            .skip(1)
            .map(|l| l.split(',').map(String::from).collect())
            .collect();
        for p in &sample {
            assert_eq!(c.lookup(&p[0]), Some((p[1].clone(), p[2].clone())), "{}", p[0]);
        }
        let rounds = 300;
        let t = std::time::Instant::now();
        for _ in 0..rounds {
            for p in &sample {
                std::hint::black_box(c.lookup(&p[0]));
            }
        }
        let n = (rounds * sample.len()) as u128;
        println!("{} lookups, {} ns each", n, t.elapsed().as_nanos() / n);
    }

    // The zero-byte variant (issue #85): the generator in `test/gen_citizens.py`, restated in
    // Rust, so that the file can be checked against its specification for every JMBG of a day,
    // misses included. Test code only: the server never answers from the seed, because real
    // citizens are not the output of a function.

    /// Output number `n` (counting from 1) of SplitMix64 seeded with `seed`. The state of
    /// SplitMix64 is a counter that grows by a constant, so output `n` is computed directly.
    /// All arithmetic wraps modulo 2^64, as the algorithm requires.
    fn splitmix(seed: u64, n: u64) -> u64 {
        let mut z = seed.wrapping_add(n.wrapping_mul(0x9E3779B97F4A7C15));
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58476D1CE4E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D049BB133111EB);
        z ^ (z >> 31)
    }

    /// What the generator made for this JMBG: (index of the first name in the male list when
    /// the serial number is below 500, else in the female list; index of the last name), or
    /// `None` if nobody has this number. Uses nothing but the JMBG and constants.
    fn derive(jmbg: &str) -> Option<(usize, usize)> {
        let (year, _, _) = jmbg::birth_date(jmbg)?; // also guarantees 13 ASCII digits
        if !(1962..=2008).contains(&year) {
            return None;
        }
        // p = DDMMYYYRRBBB as a number; person p uses outputs 4p+1, 4p+2 and 4p+3.
        let p = jmbg.as_bytes()[..12].iter().fold(0u64, |p, &c| p * 10 + (c - b'0') as u64);
        let region = p / 1000 % 100;
        let serial = p % 1000;
        // How many people exist per 1,000 serial numbers of a region and day.
        let rate = match region {
            71 => 64,
            80 => 32,
            73 => 24,
            72 | 74..=79 | 81..=89 | 91..=96 => 16,
            _ => return None,
        };
        // The top 32 bits of each output: u < 2^32, so u * u and u * 1000 fit in a u64.
        let u0 = splitmix(2027, 4 * p + 1) >> 32;
        if (u0 * 1000) >> 32 >= rate {
            return None;
        }
        let u1 = splitmix(2027, 4 * p + 2) >> 32;
        let n_first = if serial < 500 { 105 } else { 104 };
        let first = (((u1 * u1) >> 32) * n_first) >> 32;
        let u2 = splitmix(2027, 4 * p + 3) >> 32;
        let last = (((u2 * u2) >> 32) * 144) >> 32;
        Some((first as usize, last as usize))
    }

    /// The 13-digit JMBG for its first 12 digits.
    fn with_control(base: &str) -> String {
        let digits: Vec<u32> = base.bytes().map(|c| (c - b'0') as u32).collect();
        format!("{}{}", base, jmbg::control_digit(&digits))
    }

    #[test]
    fn splitmix_matches_the_reference() {
        // The published SplitMix64 test values for seed 0.
        assert_eq!(splitmix(0, 1), 0xe220a8397b1dcdaf);
        assert_eq!(splitmix(0, 2), 0x6e789e6aa1b965f4);
        assert_eq!(splitmix(0, 3), 0x06c45d188009454f);
        assert_eq!(splitmix(2027, 4 * 10199071010 + 1), 0x1015179338fb7456);
    }

    #[test]
    fn derive_matches_the_generator() {
        assert_eq!(derive("0101990710008"), None);
        assert_eq!(derive("0101990710105"), Some((2, 17))); // Stefan Mitrović
        assert_eq!(derive("0101990710407"), Some((99, 111))); // Živojin Bošković
        assert_eq!(derive("0101990720003"), Some((19, 7))); // Goran Stanković
        assert_eq!(derive("0101990720011"), None);
        assert_eq!(derive("0101990720763"), Some((53, 99))); // Mateja Tadić
        assert_eq!(derive("0101990960136"), Some((14, 40))); // Vuk Trajković
        assert_eq!(derive("0101990960217"), Some((26, 39))); // Srđan Rakić
        assert_eq!(derive("0101990715557"), None); // Ana Petrović is only in citizens.csv
        assert_eq!(derive("0101990700100"), None); // region 70 has no people
        let early = with_control("010195071000"); // born in 1950, before the file starts
        assert!(jmbg::birth_date(&early).is_some());
        assert_eq!(derive(&early), None);
    }

    /// The file against the seed, on the real file:
    /// ./scripts/dev.sh test file_matches_the_seed -- --ignored --nocapture
    #[test]
    #[ignore]
    fn file_matches_the_seed() {
        let c = Citizens::open(Path::new("data")).unwrap();
        // Straight to the big file: citizens.csv adds people the generator never made.
        let big = c.big.as_ref().expect("data/citizens.bin is missing");
        assert_eq!((big.n_male, big.n_female, big.n_last), (105, 104, 144));

        // 100 days spread over the file, every region code from 70 to 97, every serial number.
        // Kept as bytes rather than Strings: 2.8 million Strings would take far more memory.
        let mut numbers: Vec<[u8; 13]> = Vec::new();
        for i in 0..100 {
            let (y, m, d) = date::civil_from_days(big.base_day + 173 * i);
            for region in 70..=97 {
                for serial in 0..1000 {
                    let j = with_control(&format!("{:02}{:02}{:03}{}{:03}", d, m, y % 1000, region, serial));
                    numbers.push(j.as_bytes().try_into().unwrap()); // always 13 ASCII digits
                }
            }
        }
        // Every element was built from ASCII digits, so it is valid UTF-8.
        let text = |j: &[u8; 13]| std::str::from_utf8(j).unwrap().to_string();

        let (mut found, mut disagree) = (0, 0);
        for j in &numbers {
            let j = text(j);
            let from_seed = derive(&j).map(|(first, last)| {
                let first = if j.as_bytes()[9] < b'5' { first } else { big.n_male + first };
                (big.name(first).to_string(), big.name(big.n_male + big.n_female + last).to_string())
            });
            let from_file = big.lookup(&j);
            if from_file.is_some() {
                found += 1;
            }
            if from_file != from_seed {
                disagree += 1;
                if disagree <= 5 {
                    println!("{}: file {:?}, seed {:?}", j, from_file, from_seed);
                }
            }
        }
        println!("{} lookups, {} people found, {} disagreements", numbers.len(), found, disagree);
        assert_eq!(disagree, 0);

        // The two ways, timed separately over the same numbers.
        let n = numbers.len() as u128;
        let t = std::time::Instant::now();
        for j in &numbers {
            std::hint::black_box(big.lookup(std::str::from_utf8(j).unwrap()));
        }
        println!("file: {} lookups, {} ns each", n, t.elapsed().as_nanos() / n);
        let t = std::time::Instant::now();
        for j in &numbers {
            std::hint::black_box(derive(std::str::from_utf8(j).unwrap()));
        }
        println!("seed: {} lookups, {} ns each", n, t.elapsed().as_nanos() / n);
    }
}
