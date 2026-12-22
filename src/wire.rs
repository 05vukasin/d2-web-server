//! The state line format (format 1): the public state as short lines of text.
//!
//! `docs/STATE-PROTOCOL.md` is the one description of the format; this file is its encoder.
//! A message is a header line, then (on a reset) a config line, then one line per record:
//!
//! ```text
//! 110                                       header: format 1, flags 1 (RESET), version 0
//! 30,1807945200,120,5 40,...                config: one race per field, separated by spaces
//! 1010Ana Petrović                          put: start number 101, code 0, the name
//! -101                                      remove: start number 101
//! ```
//!
//! Every function appends to a `Vec<u8>` and never clears it, so a caller writes a whole message
//! into one buffer. The HTTP head around the message is not built here: every response is built
//! by `Wire::build` in `src/prepared.rs`.

use std::collections::VecDeque;

use crate::date;
use crate::model::{Race, VIP_PLACES};

/// Header flag: forget your copy; a config line follows and the records are the whole list.
pub const RESET: u8 = 1;
/// Header flag: the state will not change any more; stop asking. Set on every `/s` answer from
/// the moment the last race has closed (`model::final_at`, docs/STATE-PROTOCOL.md).
pub const FINAL: u8 = 2;
/// `Cache-Control` of every `/s` answer while the state can change: a cache (or the browser)
/// may answer for 5 seconds. An old answer is safe; it only delays a change by at most 5 s.
pub const CACHE_CONTROL: &str = "max-age=5";
/// `Cache-Control` of every `/s` answer (and of the page) once the state is final: nothing public
/// can change any more, so any cache may keep the answer for a day.
pub const CACHE_FINAL: &str = "max-age=86400";

/// `1`, one flags digit, the version in decimal, LF. `flags` is the sum of `RESET` and `FINAL`,
/// so it is always a single digit (0 to 3).
pub fn header(out: &mut Vec<u8>, flags: u8, version: u64) {
    out.push(b'1');
    out.push(b'0' + flags);
    out.extend_from_slice(version.to_string().as_bytes());
    out.push(b'\n');
}

/// The races in the order of `Race::ALL` (that position is the race code), separated by one
/// space, each as `capacity,start,offset,vip`:
/// - `capacity`: regular places;
/// - `start`: the start in Unix seconds (UTC);
/// - `offset`: Belgrade's distance from UTC at the start, in minutes, so the page can show the
///   local time without a time-zone database;
/// - `vip`: VIP places, added after the first three fields (a decoder ignores fields it does not
///   know, so a page that reads only three still works).
///
/// `skew` is the test clock shift (`date::shift`, set by `FAKE_NOW`). Only when it is not zero
/// the line ends with one more field, `t<seconds>`, that the page adds to its own clock. It starts
/// with a letter, so it can never be mistaken for a race.
pub fn config(out: &mut Vec<u8>, skew: i64) {
    for (i, race) in Race::ALL.iter().enumerate() {
        if i > 0 {
            out.push(b' ');
        }
        let start = race.start();
        let line = format!("{},{},{},{}", race.capacity(), start, date::offset(start) / 60, VIP_PLACES);
        out.extend_from_slice(line.as_bytes());
    }
    if skew != 0 {
        out.extend_from_slice(format!(" t{}", skew).as_bytes());
    }
    out.push(b'\n');
}

/// The one-digit code of an entry: bits 0 and 1 are the race (0 = 21 km, 1 = 10 km, 2 = 42 km),
/// bit 2 is set for a VIP place. So 0 to 2 are regular places and 4 to 6 VIP places.
pub fn code(race: Race, vip: bool) -> u8 {
    race.idx() as u8 | if vip { 4 } else { 0 }
}

/// One entry: the start number in three digits, the code, the name, LF.
///
/// Start numbers stay at or below 999 (they are 101 to 399 today), so three digits are always
/// enough and the name starts at a fixed position. Every byte of the name below 0x20 (a tab, a
/// line feed) is written as a space: a line feed inside a name would otherwise start a new line
/// and break the framing. UTF-8 bytes of letters like "ć" are all 0x80 or above, so they pass.
pub fn put(out: &mut Vec<u8>, num: u16, code: u8, name: &str) {
    debug_assert!(num <= 999, "start numbers have three digits");
    out.extend_from_slice(format!("{:03}", num).as_bytes());
    out.push(b'0' + code);
    for &b in name.as_bytes() {
        out.push(if b < 0x20 { b' ' } else { b });
    }
    out.push(b'\n');
}

/// The entry with this start number is gone: `-`, the number in three digits, LF.
/// Only a list of changes has removals; a full state lists only what exists.
pub fn remove(out: &mut Vec<u8>, num: u16) {
    out.extend_from_slice(format!("-{:03}\n", num).as_bytes());
}

/// The bodies of the answers to "what changed since version `version - d`?", for d = 1, 2, ...
///
/// `recent` holds the records of the last changes, one entry per change, oldest first; the last
/// entry is the change that made `version`. An entry is empty when its change touched nothing
/// public (a new account, an edit of the shirt only). Body d is a header with `flags` (never
/// RESET: the client keeps its copy; FINAL once the state is final) followed by the last d
/// entries in order.
///
/// The list stops before the first body that is not shorter than `full_len`, the body of the
/// full state: from there on the full state is the shorter answer, and it stays so, because each
/// further body only adds entries. So `result.len()` is how far back a client can get changes.
pub fn changes(version: u64, flags: u8, recent: &VecDeque<Vec<u8>>, full_len: usize) -> Vec<Vec<u8>> {
    let mut bodies = Vec::new();
    for d in 1..=recent.len() {
        let mut body = Vec::new();
        header(&mut body, flags, version);
        for entry in recent.range(recent.len() - d..) {
            body.extend_from_slice(entry);
        }
        if body.len() >= full_len {
            break;
        }
        bodies.push(body);
    }
    bodies
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The shared test vectors: the same file is read by `test/e2e.py` and, later, by the page.
    const VECTORS: &str = include_str!("../test/state_vectors.txt");

    /// `\n`, `\t` and `\\` in the vectors file stand for a line feed, a tab and a backslash.
    fn unescape(s: &str) -> String {
        let mut out = String::new();
        let mut chars = s.chars();
        while let Some(c) = chars.next() {
            if c != '\\' {
                out.push(c);
                continue;
            }
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('\\') => out.push('\\'),
                other => panic!("unknown escape \\{:?} in the vectors", other),
            }
        }
        out
    }

    /// Every case of the vectors file is replayed into a list, encoded with the functions above,
    /// and compared byte for byte with the messages the file expects: the full state (`full`) and
    /// the answer to "what changed since N?" (`since`), chosen as `prepare` in src/store.rs
    /// chooses it.
    #[test]
    fn vectors_match_the_encoder() {
        let mut list: Vec<(u16, u8, String)> = Vec::new();
        // The records of every change of the case, one entry per change, as `State::apply` keeps them.
        let mut recent: VecDeque<Vec<u8>> = VecDeque::new();
        let (mut version, mut skew, mut cases, mut sinces) = (0u64, 0i64, 0, 0);
        for (n, line) in VECTORS.lines().enumerate() {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let (word, rest) = line.split_once(' ').unwrap_or((line, ""));
            let mut change = Vec::new();
            match word {
                "skew" => skew = rest.parse().unwrap(),
                "put" | "edit" => {
                    let mut parts = rest.splitn(if word == "put" { 3 } else { 4 }, ' ');
                    if word == "edit" {
                        // An edit to another start number: the old entry goes, the new one is
                        // added at the end (docs/STATE-PROTOCOL.md, "Records").
                        let old: u16 = parts.next().unwrap().parse().unwrap();
                        list.retain(|e| e.0 != old);
                        remove(&mut change, old);
                    }
                    let num: u16 = parts.next().unwrap().parse().unwrap();
                    let code: u8 = parts.next().unwrap().parse().unwrap();
                    let name = unescape(parts.next().unwrap_or(""));
                    put(&mut change, num, code, &name);
                    // A put on a number that exists replaces it in place; otherwise it is added.
                    match list.iter_mut().find(|e| e.0 == num) {
                        Some(entry) => *entry = (num, code, name),
                        None => list.push((num, code, name)),
                    }
                }
                "remove" => {
                    let num: u16 = rest.parse().unwrap();
                    list.retain(|e| e.0 != num);
                    remove(&mut change, num);
                }
                "full" | "since" => {
                    let mut full = Vec::new();
                    header(&mut full, RESET, version);
                    config(&mut full, skew);
                    for (num, code, name) in &list {
                        put(&mut full, *num, *code, name);
                    }
                    let (got, expected) = if word == "full" {
                        (full, unescape(rest))
                    } else {
                        let (since, message) = rest.split_once(' ').unwrap();
                        let since: u64 = since.parse().unwrap();
                        let bodies = changes(version, 0, &recent, full.len());
                        let got = if since == version {
                            b"(nothing)".to_vec()
                        } else if since < version && ((version - since) as usize) <= bodies.len() {
                            bodies[(version - since - 1) as usize].clone()
                        } else {
                            full
                        };
                        sinces += 1;
                        (got, unescape(message))
                    };
                    assert_eq!(String::from_utf8(got).unwrap(), expected, "line {}", n + 1);
                    if word == "full" {
                        // The next case starts from an empty server.
                        list.clear();
                        recent.clear();
                        (version, skew, cases) = (0, 0, cases + 1);
                    }
                }
                _ => panic!("line {}: unknown word {:?}", n + 1, word),
            }
            if matches!(word, "put" | "edit" | "remove") {
                recent.push_back(change);
                version += 1;
            }
        }
        assert!(cases >= 11 && sinces >= 8, "only {} cases and {} since lines were read", cases, sinces);
    }

    /// The changes since N are never longer than the full state: the list stops before the
    /// first body that would not be shorter, and an empty record still counts as a change.
    #[test]
    fn changes_stop_before_the_full_state() {
        let mut recent = VecDeque::new();
        recent.push_back(b"-101\n".to_vec());
        recent.push_back(Vec::new()); // an account: nothing public
        recent.push_back(b"1020Petar Simi\xc4\x87\n".to_vec());
        let bodies = changes(7, 0, &recent, 100);
        assert_eq!(bodies, [b"107\n1020Petar Simi\xc4\x87\n".to_vec(), b"107\n1020Petar Simi\xc4\x87\n".to_vec(),
            b"107\n-101\n1020Petar Simi\xc4\x87\n".to_vec()]);
        // A full body of 22 bytes: the first two bodies (21 bytes) are shorter, the third (26) is not.
        assert_eq!(changes(7, 0, &recent, 22).len(), 2);
        assert_eq!(changes(7, 0, &recent, 21).len(), 0);
        assert!(changes(7, 0, &VecDeque::new(), 100).is_empty());
        // Once the state is final every body says so in its header, and only there.
        assert_eq!(changes(7, FINAL, &recent, 100)[0], b"127\n1020Petar Simi\xc4\x87\n".to_vec());
    }

    #[test]
    fn codes_flags_and_removal() {
        assert_eq!(
            [code(Race::Half, false), code(Race::Ten, false), code(Race::Full, false)],
            [0, 1, 2]
        );
        assert_eq!([code(Race::Half, true), code(Race::Ten, true), code(Race::Full, true)], [4, 5, 6]);
        let mut out = Vec::new();
        header(&mut out, RESET | FINAL, 4_294_967_295);
        remove(&mut out, 7);
        remove(&mut out, 301);
        assert_eq!(out, b"134294967295\n-007\n-301\n");
    }
}
