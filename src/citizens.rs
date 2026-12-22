//! The citizens database: JMBG -> (first name, last name).
//!
//! Two sources:
//! - `citizens.csv`: a small list of people added by hand, held entirely in memory
//! - `citizens.bin`: millions of citizens at 5 bytes per person, read from disk on demand
//!
//! Layout of `citizens.bin`:
//!   header | name dictionaries | index by day of birth | records
//! Records are grouped by day of birth, so the day is not stored in the record.
//! One record is 37 bits in 5 bytes (big-endian, so that byte order equals key order):
//!   region-70 (5 bits) | serial number BBB (10) | first name (9) | last name (13)
//! The control digit is not stored because it can be computed.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read};
use std::os::unix::fs::FileExt;
use std::path::Path;

use crate::{date, jmbg};

pub const MAGIC: &[u8; 4] = b"GRD1";
pub const RECORD: usize = 5;

/// The key within one day of birth: region and serial number.
pub fn key(region: u32, serial: u32) -> u64 {
    (((region - 70) << 10) | serial) as u64
}

#[allow(dead_code)] // the writer side lives in test/gen_citizens.py; kept here to document and test the format
pub fn pack(key: u64, first: u64, last: u64) -> [u8; RECORD] {
    let v = (key << 22) | (first << 13) | last;
    let b = v.to_be_bytes();
    [b[3], b[4], b[5], b[6], b[7]]
}

fn unpack(b: &[u8]) -> (u64, usize, usize) {
    let v = u64::from_be_bytes([0, 0, 0, b[0], b[1], b[2], b[3], b[4]]);
    (v >> 22, ((v >> 13) & 0x1FF) as usize, (v & 0x1FFF) as usize)
}

struct Big {
    file: File,
    base_day: i64,
    /// For every day: the index of its first record. The only part of the big file kept in RAM.
    index: Vec<u32>,
    male: Vec<String>,
    female: Vec<String>,
    last: Vec<String>,
    records_at: u64,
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
        (self.extra.len(), self.big.as_ref().map_or(0, |b| *b.index.last().unwrap_or(&0) as usize))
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
    fn open(file: File) -> io::Result<Big> {
        let bad = |what: &str| io::Error::new(io::ErrorKind::InvalidData, format!("citizens.bin: {}", what));
        let mut r = BufReader::new(&file);
        let mut pos = 0u64;
        let mut take = |n: usize| -> io::Result<Vec<u8>> {
            let mut buf = vec![0; n];
            r.read_exact(&mut buf)?;
            pos += n as u64;
            Ok(buf)
        };

        if take(4)? != MAGIC {
            return Err(bad("wrong format"));
        }
        let base_day = i32::from_le_bytes(take(4)?.try_into().unwrap()) as i64;
        let n_days = u32::from_le_bytes(take(4)?.try_into().unwrap()) as usize;
        let mut counts = [0usize; 3];
        for c in &mut counts {
            *c = u16::from_le_bytes(take(2)?.try_into().unwrap()) as usize;
        }
        let mut lists: Vec<Vec<String>> = Vec::new();
        for n in counts {
            let mut names = Vec::with_capacity(n);
            for _ in 0..n {
                let len = take(1)?[0] as usize;
                names.push(String::from_utf8(take(len)?).map_err(|_| bad("a name is not UTF-8"))?);
            }
            lists.push(names);
        }
        let raw = take((n_days + 1) * 4)?;
        let index = raw.chunks(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect();
        let last = lists.pop().unwrap();
        let female = lists.pop().unwrap();
        let male = lists.pop().unwrap();
        drop(r);
        Ok(Big { file, base_day, index, male, female, last, records_at: pos })
    }

    fn lookup(&self, jmbg: &str) -> Option<(String, String)> {
        let (y, m, d) = jmbg::birth_date(jmbg)?;
        let day = usize::try_from(date::days_from_civil(y, m, d) - self.base_day).ok()?;
        if day + 1 >= self.index.len() {
            return None;
        }
        let region: u32 = jmbg[7..9].parse().ok()?;
        let serial: u32 = jmbg[9..12].parse().ok()?;
        if region < 70 {
            return None;
        }
        let want = key(region, serial);

        // One disk read: every record for that day (about 2 KB).
        let (start, end) = (self.index[day] as usize, self.index[day + 1] as usize);
        let mut bucket = vec![0u8; (end - start) * RECORD];
        self.file.read_exact_at(&mut bucket, self.records_at + (start * RECORD) as u64).ok()?;

        // Binary search by key. Serial numbers below 500 are male, the rest female.
        let (mut lo, mut hi) = (0, end - start);
        while lo < hi {
            let mid = (lo + hi) / 2;
            let (k, first, last) = unpack(&bucket[mid * RECORD..]);
            if k == want {
                let firsts = if serial < 500 { &self.male } else { &self.female };
                return Some((firsts.get(first)?.clone(), self.last.get(last)?.clone()));
            }
            if k < want { lo = mid + 1 } else { hi = mid }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packing_round_trip() {
        let k = key(71, 4);
        assert_eq!(unpack(&pack(k, 300, 5000)), (k, 300, 5000));
        // Byte order follows key order.
        assert!(pack(key(71, 4), 511, 8191) < pack(key(71, 5), 0, 0));
        assert!(pack(key(71, 999), 0, 0) < pack(key(72, 0), 0, 0));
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
}
