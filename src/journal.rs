//! The journal's record format, version 1, and a scanner that reads it back without touching a file.
//!
//! The journal is UTF-8 text. Every line is one record:
//!
//! ```text
//! <payload> TAB <crc> LF
//! ```
//!
//! `<payload>` is the record's fields joined by TAB, `<crc>` is the CRC-32 of the payload bytes as
//! exactly 8 lower-case hexadecimal digits. No field may hold a byte below 0x20 or 0x7F, so a TAB
//! or an LF inside a line is always a separator. Three record types:
//!
//! - `H`, version, journal id, base_seq, next start number of race 0, 1, 2: the first line, once.
//! - `R`, seq, then the ten fields of `Registration::journal_fields`.
//! - `C`, seq, start number, time of the cancellation.
//!
//! `seq` is the version of the state a record produces; the first change ever made has seq 1. The
//! header's `base_seq` is the version described by the "snapshot records": zero or more `R`
//! records right after the header with `seq == base_seq`. After them every record has a seq one
//! higher than the one before. A missing or repeated line therefore cannot go unnoticed.
//!
//! The server writes one record per write call and waits for the disk before the next one, so a
//! crash can leave at most one unfinished record, and only at the very end (a "torn tail").
//! Anything else that fails its checksum is damage, and `scan` says so instead of skipping it.

// remove when src/store.rs uses this module
#![allow(dead_code)]

use std::io;

use crate::crc32::checksum;
use crate::model::{Race, Registration};

pub const FORMAT_VERSION: u32 = 1;
/// The longest line, LF included. The longest realistic record (a 254-byte e-mail address and
/// long names) is about 520 bytes.
pub const MAX_RECORD: usize = 1024;

#[derive(Clone, Debug)]
pub enum Event {
    Registered(Registration),
    Cancelled { num: u16, at: i64 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Header {
    /// 16 lower-case hexadecimal digits.
    pub id: String,
    pub base_seq: u64,
    /// Per race, the lowest start number that may still be handed out.
    pub next: [u16; 3],
}

#[derive(Clone, Debug)]
pub struct Record {
    pub seq: u64,
    pub event: Event,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Every byte belongs to an intact record.
    Clean,
    /// Intact records, then one unfinished record at the very end.
    TornTail,
    /// A line that fails its checksum, with more data after it than one unfinished record.
    Damaged { line: usize },
    /// The checksums are fine but the content is not something this program can interpret.
    Foreign { line: usize, reason: &'static str },
}

#[derive(Debug)]
pub struct Scan {
    pub header: Option<Header>,
    pub records: Vec<Record>,
    /// Number of bytes from the start that belong to intact records.
    pub good_len: usize,
    pub verdict: Verdict,
}

/// Appends TAB, the checksum and LF to a payload.
fn finish(payload: String) -> Vec<u8> {
    let crc = checksum(payload.as_bytes());
    let mut line = payload.into_bytes();
    line.extend_from_slice(format!("\t{:08x}\n", crc).as_bytes());
    line
}

pub fn encode_header(header: &Header) -> Vec<u8> {
    finish(format!(
        "H\t{}\t{}\t{}\t{}\t{}\t{}",
        FORMAT_VERSION, header.id, header.base_seq, header.next[0], header.next[1], header.next[2]
    ))
}

/// Fails with ErrorKind::InvalidInput if a field holds a control character or the line is too long.
pub fn encode_event(seq: u64, event: &Event) -> io::Result<Vec<u8>> {
    let payload = match event {
        Event::Registered(reg) => {
            // Check each text field before joining: after joining, the TABs we put in ourselves
            // could no longer be told apart from a TAB inside a field.
            let texts = [&reg.jmbg, &reg.first, &reg.last, &reg.email, &reg.token_hash, &reg.pay_ref];
            if texts.iter().any(|t| t.bytes().any(|b| b < 0x20 || b == 0x7F)) {
                return Err(invalid("control character in a field"));
            }
            // Numbers are written without a sign, so a negative time could not be read back.
            if reg.created < 0 {
                return Err(invalid("negative time"));
            }
            format!("R\t{}\t{}", seq, reg.journal_fields())
        }
        Event::Cancelled { num, at } => {
            if *at < 0 {
                return Err(invalid("negative time"));
            }
            format!("C\t{}\t{}\t{}", seq, num, at)
        }
    };
    // Payload, TAB, 8 digits, LF.
    if payload.len() + 10 > MAX_RECORD {
        return Err(invalid("record too long"));
    }
    Ok(finish(payload))
}

/// The error message never contains the payload: it holds JMBG and e-mail.
fn invalid(msg: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, msg)
}

/// Reads a journal from memory. Never panics, whatever the bytes are.
pub fn scan(bytes: &[u8]) -> Scan {
    let mut out = Scan { header: None, records: Vec::new(), good_len: 0, verdict: Verdict::Clean };

    // Without this rule an old journal of a single line would look like one unfinished record.
    if bytes.starts_with(b"R\t") || bytes.starts_with(b"C\t") {
        out.verdict = Verdict::Foreign { line: 1, reason: "old format without checksums" };
        return out;
    }

    let mut seqs = SeqCheck { base: 0, last: 0, in_snapshot: true };
    let mut pos = 0;
    let mut line_no = 0;
    while pos < bytes.len() {
        line_no += 1;
        let rest = &bytes[pos..];
        // An intact line has its LF within the first MAX_RECORD bytes.
        let window = &rest[..rest.len().min(MAX_RECORD)];
        let found = match window.iter().position(|&b| b == b'\n') {
            Some(end) => intact(&window[..end]).map(|payload| (payload, end + 1)),
            None => None,
        };
        let Some((payload, len)) = found else {
            // The first line that is not intact. A crash leaves at most one unfinished record, at
            // the very end: no LF in it except perhaps its last byte, and not longer than a record.
            let last_lf = rest[..rest.len() - 1].contains(&b'\n');
            out.verdict = if rest.len() <= MAX_RECORD && !last_lf {
                Verdict::TornTail
            } else {
                Verdict::Damaged { line: line_no }
            };
            return out;
        };
        if let Err(reason) = interpret(payload, line_no, &mut out, &mut seqs) {
            out.verdict = Verdict::Foreign { line: line_no, reason };
            return out;
        }
        pos += len;
        out.good_len = pos;
    }
    out
}

/// Returns the payload of a line (LF already removed) when its checksum matches.
fn intact(line: &[u8]) -> Option<&[u8]> {
    let tab = line.iter().rposition(|&b| b == b'\t')?;
    let payload = &line[..tab];
    let digits = &line[tab + 1..];
    // Compare as text, exactly 8 lower-case digits: upper case is never accepted.
    if digits.len() != 8 || !digits.iter().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b)) {
        return None;
    }
    let expected = format!("{:08x}", checksum(payload));
    if expected.as_bytes() == digits {
        Some(payload)
    } else {
        None
    }
}

/// What the sequence numbers seen so far allow next.
struct SeqCheck {
    base: u64,
    /// The seq of the last record (or `base` before the first event).
    last: u64,
    /// Still right after the header, where snapshot records may stand.
    in_snapshot: bool,
}

impl SeqCheck {
    fn accept(&mut self, seq: u64, is_registration: bool) -> Result<(), &'static str> {
        // Snapshot records exist only after a rewrite, so never with base_seq 0.
        if self.in_snapshot && is_registration && self.base > 0 && seq == self.base {
            return Ok(());
        }
        self.in_snapshot = false;
        if Some(seq) != self.last.checked_add(1) {
            return Err("sequence number out of order");
        }
        self.last = seq;
        Ok(())
    }
}

/// Checks that an intact line makes sense and adds it to the scan.
fn interpret(payload: &[u8], line_no: usize, out: &mut Scan, seqs: &mut SeqCheck) -> Result<(), &'static str> {
    // Decode one line at a time, and only after the checksum matched.
    let text = std::str::from_utf8(payload).map_err(|_| "invalid UTF-8")?;
    let f: Vec<&str> = text.split('\t').collect();
    let kind = f[0]; // `split` always yields at least one piece
    if line_no == 1 {
        if kind != "H" {
            return Err("missing header");
        }
        let header = parse_header(&f)?;
        seqs.base = header.base_seq;
        seqs.last = header.base_seq;
        out.header = Some(header);
        return Ok(());
    }
    match kind {
        "H" => Err("second header"),
        "R" => {
            if f.len() != 12 {
                return Err("bad registration");
            }
            let seq = number(f[1]).ok_or("bad registration")?;
            // `from_journal` parses with `str::parse`, which accepts a sign; ours are unsigned.
            if [f[2], f[3], f[9]].iter().any(|s| number(s).is_none()) {
                return Err("bad registration");
            }
            let reg = Registration::from_journal(&f[2..]).ok_or("bad registration")?;
            if !(reg.race.first_number()..=reg.race.last_number()).contains(&reg.num) {
                return Err("start number out of range");
            }
            seqs.accept(seq, true)?;
            out.records.push(Record { seq, event: Event::Registered(reg) });
            Ok(())
        }
        "C" => {
            if f.len() != 4 {
                return Err("bad cancellation");
            }
            let seq = number(f[1]).ok_or("bad cancellation")?;
            let num = number(f[2]).and_then(|n| u16::try_from(n).ok()).ok_or("bad cancellation")?;
            let at = number(f[3]).and_then(|n| i64::try_from(n).ok()).ok_or("bad cancellation")?;
            if !Race::ALL.iter().any(|r| (r.first_number()..=r.last_number()).contains(&num)) {
                return Err("start number out of range");
            }
            seqs.accept(seq, false)?;
            out.records.push(Record { seq, event: Event::Cancelled { num, at } });
            Ok(())
        }
        _ => Err("unknown record type"),
    }
}

fn parse_header(f: &[&str]) -> Result<Header, &'static str> {
    if f.len() != 7 {
        return Err("bad header");
    }
    if f[1] != "1" {
        return Err("unsupported format version");
    }
    let id = f[2];
    if id.len() != 16 || !id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
        return Err("bad header");
    }
    let base_seq = number(f[3]).ok_or("bad header")?;
    let mut next = [0u16; 3];
    for race in Race::ALL {
        let i = race.idx();
        let n = number(f[4 + i]).and_then(|n| u16::try_from(n).ok()).ok_or("bad header")?;
        // Numbers wrap inside the race's block, so the next one always lies inside it too.
        if !(race.first_number()..=race.last_number()).contains(&n) {
            return Err("start number out of range");
        }
        next[i] = n;
    }
    Ok(Header { id: id.to_string(), base_seq, next })
}

/// A decimal number without sign: one or more ASCII digits and nothing else.
fn number(s: &str) -> Option<u64> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Shirt;

    const VECTOR_HEADER: &[u8] = b"H\t1\t5f3a9c0e11d2b7a4\t0\t101\t201\t301\tc5851f39\n";
    const VECTOR_CANCEL: &[u8] = b"C\t2\t101\t1800000600\t2072386a\n";

    /// The registered line of the test vector, with the at-sign put in here.
    fn vector_registered() -> Vec<u8> {
        format!(
            "R\t1\t101\t0\tM\t0101990715557\tAna\tPetrović\tana{}example.rs\t1800000000\t\
             5947d7c33d783f94b3b4c1a96ebc8991ed28f1b069b71e03376cba8caa98a720\tABCD1234\te818bb4b\n",
            '@'
        )
        .into_bytes()
    }

    fn reg(num: u16, race: Race, first: &str, last: &str, email: &str) -> Registration {
        Registration {
            num,
            race,
            shirt: Shirt::M,
            jmbg: "0101990715557".to_string(),
            first: first.to_string(),
            last: last.to_string(),
            email: email.to_string(),
            created: 1_800_000_000 + num as i64,
            token_hash: "5947d7c33d783f94b3b4c1a96ebc8991ed28f1b069b71e03376cba8caa98a720".to_string(),
            pay_ref: "ABCD1234".to_string(),
        }
    }

    fn header(base_seq: u64) -> Header {
        Header { id: "5f3a9c0e11d2b7a4".to_string(), base_seq, next: [101, 201, 301] }
    }

    fn line(seq: u64, event: Event) -> Vec<u8> {
        encode_event(seq, &event).unwrap() // the sample has no control characters
    }

    /// A header and 13 records: registrations and cancellations in all three races, names with
    /// "ć", "Đ", "š", and one e-mail address of 254 bytes. Returns the lines one by one.
    fn sample_lines() -> Vec<Vec<u8>> {
        let long_email = format!("{}{}example.rs", "a".repeat(254 - 11), '@');
        assert_eq!(long_email.len(), 254);
        let events = vec![
            Event::Registered(reg(101, Race::Half, "Ana", "Petrović", "ana@example.rs")),
            Event::Registered(reg(201, Race::Ten, "Đorđe", "Šarić", "djordje@example.rs")),
            Event::Registered(reg(301, Race::Full, "Miloš", "Đukić", &long_email)),
            Event::Cancelled { num: 101, at: 1_800_000_600 },
            Event::Registered(reg(102, Race::Half, "Jelena", "Kovačević", "j@example.rs")),
            Event::Registered(reg(202, Race::Ten, "Nikola", "Stošić", "n@example.rs")),
            Event::Cancelled { num: 201, at: 1_800_000_700 },
            Event::Registered(reg(103, Race::Half, "Marija", "Ćirić", "m@example.rs")),
            Event::Registered(reg(399, Race::Full, "Dušan", "Lazić", "d@example.rs")),
            Event::Registered(reg(199, Race::Half, "Ivana", "Jović", "i@example.rs")),
            Event::Cancelled { num: 399, at: 1_800_000_800 },
            Event::Registered(reg(203, Race::Ten, "Stefan", "Đurić", "s@example.rs")),
            Event::Cancelled { num: 102, at: 1_800_000_900 },
        ];
        let mut lines = vec![encode_header(&header(0))];
        for (i, e) in events.into_iter().enumerate() {
            lines.push(line(i as u64 + 1, e));
        }
        lines
    }

    fn sample() -> Vec<u8> {
        sample_lines().concat()
    }

    fn encode_record(r: &Record) -> Vec<u8> {
        encode_event(r.seq, &r.event).unwrap() // records that were read back encode again
    }

    /// Builds a line with a correct checksum around any payload.
    fn checked(payload: &str) -> Vec<u8> {
        finish(payload.to_string())
    }

    #[test]
    fn test_vectors() {
        assert_eq!(encode_header(&header(0)), VECTOR_HEADER);
        assert_eq!(VECTOR_HEADER.len(), 44);
        let r = reg(101, Race::Half, "Ana", "Petrović", &format!("ana{}example.rs", '@'));
        let r = Registration { created: 1_800_000_000, ..r };
        let got = encode_event(1, &Event::Registered(r)).unwrap();
        assert_eq!(got, vector_registered());
        assert_eq!(got.len(), 149);
        let got = encode_event(2, &Event::Cancelled { num: 101, at: 1_800_000_600 }).unwrap();
        assert_eq!(got, VECTOR_CANCEL);
        assert_eq!(got.len(), 28);
    }

    #[test]
    fn round_trip() {
        let bytes = sample();
        assert!(bytes.len() < 3000);
        let s = scan(&bytes);
        assert_eq!(s.verdict, Verdict::Clean);
        assert_eq!(s.header, Some(header(0)));
        assert_eq!(s.good_len, bytes.len());
        let mut again = encode_header(s.header.as_ref().unwrap());
        for r in &s.records {
            again.extend(encode_record(r));
        }
        assert_eq!(again, bytes);
    }

    #[test]
    fn truncation_at_every_byte() {
        let lines = sample_lines();
        let bytes = lines.concat();
        // Offsets just past each LF.
        let mut ends = Vec::new();
        let mut at = 0;
        for l in &lines {
            at += l.len();
            ends.push(at);
        }
        for cut in 0..=bytes.len() {
            let s = scan(&bytes[..cut]);
            let complete = ends.iter().filter(|&&e| e <= cut).count();
            let good = if complete == 0 { 0 } else { ends[complete - 1] };
            assert_eq!(s.good_len, good, "cut {}", cut);
            // The header is line 1; records are the complete lines after it.
            assert_eq!(s.records.len(), complete.saturating_sub(1), "cut {}", cut);
            for (i, r) in s.records.iter().enumerate() {
                assert_eq!(encode_record(r), lines[i + 1]);
            }
            let expected = if cut == good { Verdict::Clean } else { Verdict::TornTail };
            assert_eq!(s.verdict, expected, "cut {}", cut);
        }
    }

    #[test]
    fn every_single_bit_flip_is_detected() {
        let lines = sample_lines();
        let bytes = lines.concat();
        // Where the second-to-last line starts.
        let tail_start = bytes.len() - lines[lines.len() - 1].len() - lines[lines.len() - 2].len();
        let mut copy = bytes.clone();
        for bit in 0..bytes.len() * 8 {
            let byte = bit / 8;
            copy[byte] ^= 1 << (bit % 8);
            let s = scan(&copy);
            assert_ne!(s.verdict, Verdict::Clean, "bit {}", bit);
            for (i, r) in s.records.iter().enumerate() {
                assert_eq!(encode_record(r), lines[i + 1], "bit {}", bit);
            }
            if byte < tail_start {
                assert!(matches!(s.verdict, Verdict::Damaged { .. }), "bit {}: {:?}", bit, s.verdict);
            }
            copy[byte] ^= 1 << (bit % 8);
        }
    }

    #[test]
    fn damage_in_the_middle_is_not_a_torn_tail() {
        let lines = sample_lines();
        let mut bytes = lines.concat();
        // Change one character in line 3; the checksum no longer matches.
        let at = lines[0].len() + lines[1].len() + 3;
        bytes[at] = b'9';
        let s = scan(&bytes);
        assert_eq!(s.verdict, Verdict::Damaged { line: 3 });
        assert_eq!(s.good_len, lines[0].len() + lines[1].len());
        assert_eq!(s.records.len(), 1);
    }

    #[test]
    fn two_unfinished_lines_are_not_a_torn_tail() {
        let lines = sample_lines();
        let mut bytes = lines[..3].concat();
        let good = bytes.len();
        bytes.extend_from_slice(&lines[3][..20]);
        bytes.push(b'\n');
        bytes.extend_from_slice(&lines[4][..20]);
        let s = scan(&bytes);
        assert_eq!(s.verdict, Verdict::Damaged { line: 4 });
        assert_eq!(s.good_len, good);
        assert_eq!(s.records.len(), 2);
    }

    #[test]
    fn old_format_is_refused() {
        let a = reg(101, Race::Half, "Ana", "Petrović", "a@example.rs").to_journal();
        let input = format!("{}\nC\t101\n", a);
        let s = scan(input.as_bytes());
        assert_eq!(s.verdict, Verdict::Foreign { line: 1, reason: "old format without checksums" });
        assert!(s.records.is_empty());
        assert_eq!(s.good_len, 0);
    }

    #[test]
    fn sequence_gap_is_refused() {
        let lines = sample_lines();
        let mut bytes = lines[..3].concat();
        bytes.extend(line(4, Event::Cancelled { num: 101, at: 1_800_000_600 }));
        let s = scan(&bytes);
        assert_eq!(s.verdict, Verdict::Foreign { line: 4, reason: "sequence number out of order" });
        assert_eq!(s.records.len(), 2);
        assert_eq!(s.good_len, lines[..3].concat().len());
    }

    #[test]
    fn repeated_record_is_refused() {
        let lines = sample_lines();
        let mut bytes = lines[..3].concat();
        bytes.extend_from_slice(&lines[2]);
        let s = scan(&bytes);
        assert_eq!(s.verdict, Verdict::Foreign { line: 4, reason: "sequence number out of order" });
        assert_eq!(s.records.len(), 2);
    }

    #[test]
    fn unknown_type_is_refused() {
        let mut bytes = encode_header(&header(0));
        bytes.extend(checked("X\t5"));
        let s = scan(&bytes);
        assert_eq!(s.verdict, Verdict::Foreign { line: 2, reason: "unknown record type" });
    }

    #[test]
    fn newer_version_is_refused() {
        let bytes = checked("H\t2\t5f3a9c0e11d2b7a4\t0\t101\t201\t301");
        let s = scan(&bytes);
        assert_eq!(s.verdict, Verdict::Foreign { line: 1, reason: "unsupported format version" });
        assert!(s.header.is_none());
    }

    #[test]
    fn snapshot_records_then_events() {
        let mut bytes = encode_header(&header(7));
        bytes.extend(line(7, Event::Registered(reg(101, Race::Half, "Ana", "Petrović", "a@example.rs"))));
        bytes.extend(line(7, Event::Registered(reg(201, Race::Ten, "Đorđe", "Šarić", "d@example.rs"))));
        bytes.extend(line(8, Event::Registered(reg(102, Race::Half, "Ivana", "Jović", "i@example.rs"))));
        bytes.extend(line(9, Event::Cancelled { num: 101, at: 1_800_000_600 }));
        let s = scan(&bytes);
        assert_eq!(s.verdict, Verdict::Clean);
        assert_eq!(s.header.as_ref().map(|h| h.base_seq), Some(7));
        let seqs: Vec<u64> = s.records.iter().map(|r| r.seq).collect();
        assert_eq!(seqs, [7, 7, 8, 9]);

        // A snapshot record after the first event is out of order.
        bytes.extend(line(7, Event::Registered(reg(103, Race::Half, "Marija", "Ćirić", "m@example.rs"))));
        let s = scan(&bytes);
        assert_eq!(s.verdict, Verdict::Foreign { line: 6, reason: "sequence number out of order" });
    }

    #[test]
    fn encoder_refuses_control_characters() {
        for email in ["a\tb@example.rs", "a\nb@example.rs"] {
            let e = Event::Registered(reg(101, Race::Half, "Ana", "Petrović", email));
            let err = encode_event(1, &e).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        }
    }

    #[test]
    fn encoder_refuses_an_oversized_record() {
        let e = Event::Registered(reg(101, Race::Half, &"x".repeat(600), &"y".repeat(400), "a@example.rs"));
        let err = encode_event(1, &e).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn number_outside_the_race_block_is_refused() {
        let mut bytes = encode_header(&header(0));
        bytes.extend(line(1, Event::Registered(reg(200, Race::Half, "Ana", "Petrović", "a@example.rs"))));
        let s = scan(&bytes);
        assert_eq!(s.verdict, Verdict::Foreign { line: 2, reason: "start number out of range" });
    }
}
