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
//! or an LF inside a line is always a separator. Five record types:
//!
//! - `H`, version, journal id, base_seq, next start number of race 0, 1, 2: the first line, once.
//! - `R`, seq, then the eleven fields of `Registration::journal_fields`. The eleventh, `1` for a
//!   VIP place and `0` for a regular one, came later: an `R` line with only ten fields was written
//!   by an older server and is read as a regular place, so old journals keep loading.
//! - `C`, seq, start number, time of the cancellation.
//! - `E`, seq, old start number, new start number, race index, shirt: a logged-in user edited a
//!   registration. "Registration <old> is now number <new> in race <race> with shirt <shirt>."
//!   When only the shirt changed, the two numbers are the same.
//! - `A`, seq, then the ten fields of `Account::journal_fields`: a new user account. It holds the
//!   salt and the PBKDF2 hash of the password, never the password itself. It changes nothing in
//!   the public state, but it is a change all the same and takes a sequence number like any other.
//!
//! `seq` is the version of the state a record produces; the first change ever made has seq 1. The
//! header's `base_seq` is the version described by the "snapshot records": zero or more `A` and
//! `R` records right after the header with `seq == base_seq`. After them every record has a seq
//! one higher than the one before. A missing or repeated line therefore cannot go unnoticed.
//! Snapshot records exist only in a file written by `Journal::rewrite`: the live accounts and
//! registrations of version `base_seq`, without the history that led to them.
//!
//! The server writes one record per write call and waits for the disk before the next one, so a
//! crash can leave at most one unfinished record, and only at the very end (a "torn tail").
//! Anything else that fails its checksum is damage, and `scan` says so instead of skipping it.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use crate::accounts::Account;
use crate::crc32::checksum;
use crate::crypto;
use crate::model::{Race, Registration, Shirt};

pub const FORMAT_VERSION: u32 = 1;
/// The longest line, LF included. The longest realistic record (a 254-byte e-mail address and
/// long names) is about 520 bytes.
pub const MAX_RECORD: usize = 1024;

#[derive(Clone, Debug)]
pub enum Event {
    Registered(Registration),
    Cancelled { num: u16, at: i64 },
    AccountCreated(Account),
    /// An edit by the owner's account: the registration with start number `old` now has number
    /// `new` (the same as `old` when the race did not change), race `race` and shirt `shirt`.
    /// Everything else about it (name, package, payment reference, date) stays as it was.
    Edited { old: u16, new: u16, race: Race, shirt: Shirt },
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
        Event::AccountCreated(acc) => {
            // The same rule as for a registration: no field may hold a TAB, an LF or another
            // control character, or the line could not be split back into the same fields.
            let texts = [&acc.username, &acc.salt, &acc.hash, &acc.jmbg, &acc.first, &acc.last, &acc.email];
            if texts.iter().any(|t| t.bytes().any(|b| b < 0x20 || b == 0x7F)) {
                return Err(invalid("control character in a field"));
            }
            if acc.created < 0 {
                return Err(invalid("negative time"));
            }
            format!("A\t{}\t{}", seq, acc.journal_fields())
        }
        // Only numbers and a shirt size from a fixed list: nothing that could hold a TAB.
        Event::Edited { old, new, race, shirt } => {
            format!("E\t{}\t{}\t{}\t{}\t{}", seq, old, new, race.idx(), shirt.as_str())
        }
    };
    // Payload, TAB, 8 digits, LF.
    if payload.len() + 10 > MAX_RECORD {
        return Err(invalid("record too long"));
    }
    Ok(finish(payload))
}

/// The error message never contains the payload: it holds JMBG, e-mail and password hashes.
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

    let mut seqs = SeqCheck { base: 0, last: 0, in_snapshot: true, lenient: false };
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

/// A line of a damaged journal that `scan_lenient` could not keep: where it is in the file, never
/// what it holds (it may hold a JMBG, an e-mail address or a password hash).
#[derive(Debug, PartialEq, Eq)]
pub struct Lost {
    /// Counted from 1, as in `Verdict::Damaged`.
    pub line: usize,
    /// Of its first byte, from the start of the file.
    pub offset: usize,
    /// Its bytes, the LF included.
    pub len: usize,
}

/// Like `scan`, but never stops: every line that is intact (checksum correct) and understood is
/// returned, every other line is listed as lost. Only for `salvage` (src/store.rs), which a
/// person runs on a journal that `scan` calls `Damaged`. The same `intact` and `interpret` as
/// `scan`; what differs: sequence numbers need not follow each other (around a lost line they
/// cannot), and a header anywhere but on line 1 is lost. A line is the bytes up to and with an
/// LF, so damage that removes or adds an LF changes the line count after it: the numbers refer
/// to the damaged file as it is. Never panics, whatever the bytes are.
pub fn scan_lenient(bytes: &[u8]) -> (Option<Header>, Vec<Record>, Vec<Lost>) {
    let mut out = Scan { header: None, records: Vec::new(), good_len: 0, verdict: Verdict::Clean };
    let mut seqs = SeqCheck { base: 0, last: 0, in_snapshot: false, lenient: true };
    let mut lost = Vec::new();
    let (mut pos, mut line_no) = (0, 0);
    while pos < bytes.len() {
        line_no += 1;
        let rest = &bytes[pos..];
        let len = rest.iter().position(|&b| b == b'\n').map_or(rest.len(), |end| end + 1);
        // No LF (the end of the file), or longer than any record: lost without a look inside.
        let kept = rest[len - 1] == b'\n'
            && len <= MAX_RECORD
            && intact(&rest[..len - 1]).is_some_and(|payload| interpret(payload, line_no, &mut out, &mut seqs).is_ok());
        if !kept {
            lost.push(Lost { line: line_no, offset: pos, len });
        }
        pos += len;
    }
    (out.header, out.records, lost)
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
    /// `scan_lenient`: any seq above 0 is accepted. (0 never: a seq of 0 in a salvaged journal
    /// would become its `base_seq`, and `scan` allows snapshot records only above 0.)
    lenient: bool,
}

impl SeqCheck {
    /// `may_be_snapshot`: the record is of a kind a rewrite writes (`R` or `A`).
    fn accept(&mut self, seq: u64, may_be_snapshot: bool) -> Result<(), &'static str> {
        if self.lenient {
            return if seq > 0 { Ok(()) } else { Err("sequence number out of order") };
        }
        // Snapshot records exist only after a rewrite, so never with base_seq 0.
        if self.in_snapshot && may_be_snapshot && self.base > 0 && seq == self.base {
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
            // 12 fields: the letter, seq and the eleven of a registration. 11 fields: a line
            // written before the VIP field existed (`Registration::from_journal` reads it as regular).
            if f.len() != 12 && f.len() != 13 {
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
        "A" => {
            if f.len() != 12 {
                return Err("bad account");
            }
            let seq = number(f[1]).ok_or("bad account")?;
            // Id, rounds and creation time: unsigned numbers, as for a registration.
            if [f[2], f[5], f[11]].iter().any(|s| number(s).is_none()) {
                return Err("bad account");
            }
            let account = Account::from_journal(&f[2..]).ok_or("bad account")?;
            // A rewrite keeps every account (nothing ever removes one), so an account may be a
            // snapshot record too.
            seqs.accept(seq, true)?;
            out.records.push(Record { seq, event: Event::AccountCreated(account) });
            Ok(())
        }
        "E" => {
            if f.len() != 6 {
                return Err("bad edit");
            }
            let seq = number(f[1]).ok_or("bad edit")?;
            let old = number(f[2]).and_then(|n| u16::try_from(n).ok()).ok_or("bad edit")?;
            let new = number(f[3]).and_then(|n| u16::try_from(n).ok()).ok_or("bad edit")?;
            let race = number(f[4]).and_then(|n| usize::try_from(n).ok()).and_then(Race::from_idx).ok_or("bad edit")?;
            let shirt = Shirt::parse(f[5]).ok_or("bad edit")?;
            // The old number may be in any race's block, the new one must be in its race's block.
            if !Race::ALL.iter().any(|r| (r.first_number()..=r.last_number()).contains(&old))
                || !(race.first_number()..=race.last_number()).contains(&new)
            {
                return Err("start number out of range");
            }
            seqs.accept(seq, false)?;
            out.records.push(Record { seq, event: Event::Edited { old, new, race, shirt } });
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

/// The journal's name inside the data directory.
pub const FILE_NAME: &str = "registrations.log";
/// The name a rewritten journal is written under before it is renamed over `FILE_NAME`.
pub const NEW_FILE_NAME: &str = "registrations.log.new";

/// The open journal: one file handle for reading at start and appending afterwards.
pub struct Journal {
    /// Opened for reading and appending (O_APPEND: every write goes to the current end).
    file: File,
    /// The data directory, kept open: a directory is synced through a handle to it, and this
    /// handle holds the exclusive lock that keeps a second server out of the folder. The kernel
    /// ties the lock to the open handle, so the field must live (never be reopened or dropped) as
    /// long as the server runs. `rewrite` syncs it after renaming the new journal into place.
    dir: File,
    path: PathBuf,
    id: String,
    /// Sequence number of the last record (`base_seq` if there is none): the version of the state.
    seq: u64,
    /// File length after the last record known to be on disk. A failed write is cut back to it.
    len: u64,
    /// Records in the file, the header not counted.
    records: usize,
    /// Set when a failed write could not be undone; from then on every append is refused.
    failed: bool,
}

/// What `Journal::open` found: the journal, ready to append, and what to replay.
pub struct Opened {
    pub journal: Journal,
    pub header: Header,
    pub records: Vec<Record>,
}

impl Journal {
    /// Opens `registrations.log` in `dir`, creating it if it is missing, and checks it record by
    /// record. An unfinished record at the very end is cut off and kept in `registrations.log.cut`.
    /// Damage anywhere else, and a file this version cannot read, fail with
    /// ErrorKind::InvalidData: `main` then refuses to start. Messages never hold record contents.
    pub fn open(dir: &Path) -> io::Result<Opened> {
        let dir_file = lock(dir)?;
        let path = dir.join(FILE_NAME);
        // A leftover of a rewrite that a crash interrupted before its rename (step 2 of
        // `rewrite`). The journal itself is complete, so the leftover is not needed; it is
        // deleted at once because it may hold the JMBG and e-mail of people who have cancelled.
        remove_if_present(&dir.join(NEW_FILE_NAME))?;
        // One handle for both reading and appending. Mode 0600 (applied only when the file is
        // created here): the journal holds JMBGs and e-mail addresses, other local users must
        // not read it.
        let mut file = OpenOptions::new().read(true).append(true).create(true).mode(0o600).open(&path)?;
        // O_APPEND moves only writes to the end; reading starts at the beginning.
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        let found = scan(&bytes);
        if let Some(e) = refusal(&path, &found.verdict) {
            return Err(e);
        }

        if found.verdict == Verdict::TornTail {
            // The trace of a crash in the middle of a write that no client was told about. Keep
            // the bytes aside first (and on disk), only then remove them from the journal.
            let tail = &bytes[found.good_len..];
            let mut cut_path = path.clone().into_os_string();
            cut_path.push(".cut");
            let mut cut = OpenOptions::new().append(true).create(true).mode(0o600).open(&cut_path)?;
            cut.write_all(tail)?;
            cut.sync_all()?;
            // `set_len` works on a file opened with O_APPEND; later writes go to the new end.
            file.set_len(found.good_len as u64)?;
            file.sync_all()?;
            eprintln!(
                "journal: removed {} bytes of an unfinished record at the end of {}. The server stopped \
                 in the middle of a write; no client was told that it succeeded. The bytes are kept in {}",
                tail.len(),
                path.display(),
                Path::new(&cut_path).display()
            );
        }

        // No header: the file is empty, or its header line was never finished. Start a new journal.
        let (header, records, len) = match found.header {
            Some(header) => (header, found.records, found.good_len as u64),
            None => {
                let header = Header { id: crypto::random_hex(8)?, base_seq: 0, next: Race::ALL.map(Race::first_number) };
                let line = encode_header(&header);
                file.write_all(&line)?;
                file.sync_all()?;
                (header, Vec::new(), line.len() as u64)
            }
        };

        // Always, not only after creating the file: POSIX promises that the name of a new file
        // survives a power cut only after its directory was synced, and an earlier run may have
        // created the file (or the .cut file) and died before doing so.
        dir_file.sync_all()?;

        let seq = records.last().map_or(header.base_seq, |r| r.seq);
        let journal = Journal {
            file,
            dir: dir_file,
            path,
            id: header.id.clone(),
            seq,
            len,
            records: records.len(),
            failed: false,
        };
        Ok(Opened { journal, header, records })
    }

    /// Writes one record and waits until it is on disk. Returns its sequence number.
    ///
    /// The whole record, line feed included, goes out in one write call, then fdatasync. If either
    /// fails, the file is cut back to where it was, so the next record is not glued to half a
    /// line. A failed fdatasync is never retried: on Linux the kernel may drop the unwritten
    /// pages and report success on the next call, which would acknowledge data that is not on disk.
    pub fn append(&mut self, event: &Event) -> io::Result<u64> {
        if self.failed {
            return Err(io::Error::other("the journal is closed after a write error"));
        }
        let line = encode_event(self.seq + 1, event)?; // nothing was written if this fails
        // sync_data (fdatasync) writes the data and the new length but skips the modification
        // time, which nothing here needs.
        let written = self.file.write_all(&line).and_then(|_| self.file.sync_data());
        if let Err(e) = written {
            // Leave no half record behind: the next record would be glued to it.
            if self.file.set_len(self.len).and_then(|_| self.file.sync_data()).is_err() {
                self.failed = true;
                eprintln!(
                    "journal: writing failed ({}) and could not be undone; no further changes are \
                     accepted until the server is restarted",
                    e
                );
            }
            return Err(e);
        }
        self.len += line.len() as u64;
        self.seq += 1;
        self.records += 1;
        Ok(self.seq)
    }

    /// The version of the state: the sequence number of the last record. It is the same before
    /// and after a restart.
    pub fn seq(&self) -> u64 {
        self.seq
    }

    /// The journal's random id; it changes only when a journal is created anew.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Records in the file, the header not counted.
    pub fn records(&self) -> usize {
        self.records
    }

    /// True after a write error that could not be undone: no further changes until a restart.
    pub fn failed(&self) -> bool {
        self.failed
    }

    /// Replaces the file by `header + events`: the same journal id, `base_seq` = the current
    /// version, the given next start numbers, then every event with `seq == base_seq`. The
    /// version does not change: the next `append` gets `seq() + 1`, as it would have without the
    /// rewrite. `events` must rebuild the current state when replayed on top of `next`
    /// (`State::to_events` in src/store.rs).
    ///
    /// The caller holds the state write lock (or the server is not listening yet), so no other
    /// record can be appended in between. The work done under it: encoding `events.len()`
    /// records in memory, then the seven system calls of `replace_file` and the close of the
    /// old handle.
    ///
    /// On an error before the rename the old journal stays in use and nothing is lost. On an
    /// error after the rename the journal is marked failed (see `replace_file`). Either way the
    /// outcome is printed here, so callers only need to look at `failed()`.
    pub fn rewrite(&mut self, events: &[Event], next: [u16; 3]) -> io::Result<()> {
        if self.failed {
            return Err(io::Error::other("the journal is closed after a write error"));
        }
        let mut content = encode_header(&Header { id: self.id.clone(), base_seq: self.seq, next });
        for event in events {
            match encode_event(self.seq, event) {
                Ok(line) => content.extend_from_slice(&line),
                Err(e) => {
                    // Nothing was written yet. Cannot happen for events that were appended once.
                    eprintln!("journal: rewriting failed ({}); continuing with the old file", e);
                    return Err(e);
                }
            }
        }
        match self.replace_file(&content) {
            Ok(file) => {
                let removed = self.records - events.len().min(self.records);
                // The old handle is closed here; its file has no name any more and is freed.
                self.file = file;
                self.len = content.len() as u64;
                self.records = events.len();
                println!("journal: rewritten, {} records removed, version {}", removed, self.seq);
                Ok(())
            }
            Err(e) if self.failed => {
                eprintln!(
                    "journal: the rewritten journal may not be on disk ({}); no further changes are \
                     accepted until the server is restarted",
                    e
                );
                Err(e)
            }
            Err(e) => {
                eprintln!("journal: rewriting failed ({}); continuing with the old file", e);
                Err(e)
            }
        }
    }

    /// Salvage only (src/store.rs): takes the lock on the data folder exactly as `open` does, so
    /// it cannot run while a server uses the folder, and reads the journal without changing
    /// anything. Returns the journal (only `replace_with` may be called on it), its bytes and
    /// the strict scan. A missing journal is an error: there is nothing to salvage.
    pub fn open_for_salvage(dir: &Path) -> io::Result<(Journal, Vec<u8>, Scan)> {
        let dir_file = lock(dir)?;
        let path = dir.join(FILE_NAME);
        // Read-only: `replace_with` gives the new journal its own handle and drops it.
        let mut file = File::open(&path)?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        let found = scan(&bytes);
        let journal = Journal {
            file,
            dir: dir_file,
            path,
            id: String::new(),
            seq: 0,
            len: 0,
            records: 0,
            failed: false,
        };
        Ok((journal, bytes, found))
    }

    /// Salvage only: gives the damaged journal a second name, `registrations.log.damaged` (or
    /// `registrations.log.damaged-<unix time>` if that one is taken), then puts `header` and
    /// `events` (each with `seq == header.base_seq`, snapshot records) in its place with
    /// `replace_file`. Returns the second name.
    ///
    /// A hard link, not a rename: renaming the original away and then the new file in would
    /// leave, after a crash between the two, no journal at all, and the next start would create
    /// an empty one. With the link the original always has a name and is never deleted. If the
    /// link fails (a file system without hard links), nothing has changed.
    pub fn replace_with(&mut self, header: &Header, events: &[Event]) -> io::Result<PathBuf> {
        let mut content = encode_header(header);
        for event in events {
            content.extend(encode_event(header.base_seq, event)?); // before anything is touched
        }
        let mut damaged = self.path.clone().into_os_string();
        damaged.push(".damaged");
        let mut damaged = PathBuf::from(damaged);
        if let Err(e) = std::fs::hard_link(&self.path, &damaged) {
            if e.kind() != io::ErrorKind::AlreadyExists {
                return Err(e);
            }
            // An earlier salvage left its original: keep both.
            let mut other = damaged.into_os_string();
            other.push(format!("-{}", crate::date::now()));
            damaged = PathBuf::from(other);
            std::fs::hard_link(&self.path, &damaged)?;
        }
        // The directory sync at the end of `replace_file` also puts the new name on disk.
        self.replace_file(&content)?;
        Ok(damaged)
    }

    /// Puts `content` in place of the journal, atomically, and returns a handle to the new file
    /// (read and append, like the one `open` makes). The steps and what a crash (kill -9 or a
    /// power cut) at any point leaves at the next start:
    ///
    /// 1. delete a leftover `registrations.log.new`;
    /// 2. create it (mode 0600, `create_new`), write `content` with one `write_all`, fsync it;
    /// 3. rename it over `registrations.log`;
    /// 4. fsync the directory, so the rename itself is on disk.
    ///
    /// | Crash                    | On disk at the next start              | Result                       |
    /// |--------------------------|----------------------------------------|------------------------------|
    /// | during 1 or 2            | old journal, maybe a partial `.new`    | old journal; `.new` deleted  |
    /// | between 3 and 4, or in 4 | the name leads to the old or the new file | both: same state, same version |
    /// | after 4                  | new journal                            | as intended                  |
    ///
    /// rename(2) replaces the name in one step: at no moment, and after no crash, does the name
    /// lead to a mix of the two files or to nothing. The new file is synced before the rename,
    /// so the name can never lead to a file whose content is not on disk yet.
    ///
    /// System calls, when the kernel takes the whole buffer at once: unlink, openat, write,
    /// fsync, rename, fsync (directory): six; `rewrite` adds the close of the old handle.
    ///
    /// An error in 1 to 3 deletes `.new` (best effort) and leaves the journal untouched. An error
    /// in 4 comes after the rename, which may then be lost in a power cut together with any
    /// record appended to the new file: `self.failed` is set, as after a write that could not be
    /// undone in `append`.
    fn replace_file(&mut self, content: &[u8]) -> io::Result<File> {
        let new_path = self.path.with_file_name(NEW_FILE_NAME);
        let placed: io::Result<File> = (|| {
            remove_if_present(&new_path)?;
            // Not `File::create`: it would truncate whatever the name leads to, a symlink
            // included. And O_APPEND cannot be combined with truncation anyway. Delete first,
            // then O_CREAT | O_EXCL, which never opens an existing file.
            let mut file =
                OpenOptions::new().read(true).append(true).create_new(true).mode(0o600).open(&new_path)?;
            file.write_all(content)?;
            // Before the rename: renaming a file whose data is not on disk can leave an empty
            // journal after a power cut.
            file.sync_all()?;
            std::fs::rename(&new_path, &self.path)?;
            Ok(file)
        })();
        let file = match placed {
            Ok(file) => file,
            Err(e) => {
                let _ = std::fs::remove_file(&new_path); // the old journal never changed
                return Err(e);
            }
        };
        if let Err(e) = self.dir.sync_all() {
            self.failed = true;
            return Err(e);
        }
        Ok(file)
    }
}

/// Opens the data directory and takes the exclusive lock on it: one server (or one salvage) per
/// data folder. Two servers would each replay the journal, keep their own state and append: the
/// same start number handed out twice, places filled twice, and a journal the next start
/// refuses. `try_lock` is flock(fd, LOCK_EX | LOCK_NB) on Linux; it works on a directory handle
/// and is released by the kernel when the process ends in any way, kill -9 included, so there is
/// no lock file to clean up and no stale lock.
///
/// The directory is locked, not the journal: a rewrite renames a new journal over the old one,
/// and a lock on the old file would then protect nothing. And it is locked before the journal is
/// read, or a second server could cut off as "unfinished" a record that the first one is in the
/// middle of writing. The returned handle holds the lock; see `Journal::dir`.
fn lock(dir: &Path) -> io::Result<File> {
    let dir_file = File::open(dir)?;
    match dir_file.try_lock() {
        Ok(()) => Ok(dir_file),
        Err(std::fs::TryLockError::WouldBlock) => {
            Err(io::Error::other(format!("another server is already using {}", dir.display())))
        }
        Err(std::fs::TryLockError::Error(e)) => Err(e),
    }
}

/// Why the server must not start on a journal with this verdict, as an error of kind
/// InvalidData (exit status 3 in `main`), or `None` when it may. Shared by `Journal::open` and
/// the salvage, so both print the same words. The message never holds record contents.
pub fn refusal(path: &Path, verdict: &Verdict) -> Option<io::Error> {
    let msg = match verdict {
        Verdict::Clean | Verdict::TornTail => return None,
        // A skipped line could have been a registration or a cancellation; only a person can
        // tell which, so the server does not guess. Salvage keeps the rest; a person runs it.
        Verdict::Damaged { line } => format!(
            "journal: {} is damaged at line {} and intact records follow it. A crash cannot cause \
             this, so the server will not guess what the line was. Restore a backup, or run \
             \"{} salvage\" to keep every intact record.",
            path.display(),
            line,
            std::env::args().next().unwrap_or_else(|| "d2-web-server".to_string())
        ),
        Verdict::Foreign { line, reason } => format!(
            "journal: {}, line {}: {}. The file is intact but this version of the server cannot use it.",
            path.display(),
            line,
            reason
        ),
    };
    Some(io::Error::new(io::ErrorKind::InvalidData, msg))
}

/// Deletes a file; a file that is not there is not an error.
fn remove_if_present(path: &Path) -> io::Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Opens a folder in a test, waiting while it still looks taken: a child process that another
    /// test is starting holds, between its fork and its exec, a copy of the lock we just closed
    /// (the same race is explained at `open` in the tests of `src/store.rs`).
    fn open(dir: &Path) -> Opened {
        for _ in 0..400 {
            match Journal::open(dir) {
                Ok(opened) => return opened,
                Err(e) if e.to_string().contains("already using") => {
                    std::thread::sleep(std::time::Duration::from_millis(5))
                }
                Err(e) => panic!("cannot open {}: {}", dir.display(), e),
            }
        }
        panic!("{} stayed locked for two seconds", dir.display());
    }

    const VECTOR_HEADER: &[u8] = b"H\t1\t5f3a9c0e11d2b7a4\t0\t101\t201\t301\tc5851f39\n";
    const VECTOR_CANCEL: &[u8] = b"C\t2\t101\t1800000600\t2072386a\n";

    /// The registered line of the test vector, with the at-sign put in here.
    fn vector_registered() -> Vec<u8> {
        format!(
            "R\t1\t101\t0\tM\t0101990715557\tAna\tPetrović\tana{}example.rs\t1800000000\t\
             5947d7c33d783f94b3b4c1a96ebc8991ed28f1b069b71e03376cba8caa98a720\tABCD1234\t0\tf9fc8dc8\n",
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
            vip: false,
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
        assert_eq!(got.len(), 151);
        let got = encode_event(2, &Event::Cancelled { num: 101, at: 1_800_000_600 }).unwrap();
        assert_eq!(got, VECTOR_CANCEL);
        assert_eq!(got.len(), 28);
        let got = encode_event(3, &Event::Edited { old: 101, new: 201, race: Race::Ten, shirt: Shirt::XL }).unwrap();
        assert_eq!(got, b"E\t3\t101\t201\t1\tXL\tf54b4bfc\n");
    }

    /// The registration line as the server wrote it before the VIP field existed: ten fields,
    /// checksum e818bb4b. It must still load, as a regular place, and with the next record's
    /// sequence number following on as usual.
    #[test]
    fn registration_without_the_vip_field_still_loads() {
        let old = format!(
            "R\t1\t101\t0\tM\t0101990715557\tAna\tPetrović\tana{}example.rs\t1800000000\t\
             5947d7c33d783f94b3b4c1a96ebc8991ed28f1b069b71e03376cba8caa98a720\tABCD1234\te818bb4b\n",
            '@'
        );
        let mut bytes = VECTOR_HEADER.to_vec();
        bytes.extend(old.as_bytes());
        bytes.extend(line(2, Event::Registered(Registration { vip: true, ..reg(201, Race::Ten, "Ana", "Petrović", "a@example.rs") })));
        let s = scan(&bytes);
        assert_eq!(s.verdict, Verdict::Clean);
        let vips: Vec<bool> = s
            .records
            .iter()
            .map(|r| match &r.event {
                Event::Registered(reg) => reg.vip,
                other => panic!("expected a registration, got {:?}", other),
            })
            .collect();
        assert_eq!(vips, [false, true]);
    }

    /// An edit record is read back field by field; numbers outside their blocks, an unknown
    /// shirt and a wrong field count are refused.
    #[test]
    fn edit_record_round_trip() {
        let mut bytes = encode_header(&header(0));
        bytes.extend(line(1, Event::Registered(reg(101, Race::Half, "Ana", "Petrović", "a@example.rs"))));
        bytes.extend(line(2, Event::Edited { old: 101, new: 101, race: Race::Half, shirt: Shirt::L }));
        bytes.extend(line(3, Event::Edited { old: 101, new: 201, race: Race::Ten, shirt: Shirt::L }));
        let s = scan(&bytes);
        assert_eq!(s.verdict, Verdict::Clean);
        let mut again = encode_header(&header(0));
        for r in &s.records {
            again.extend(encode_record(r));
        }
        assert_eq!(again, bytes);

        for (payload, reason) in [
            ("E\t2\t101\t150\t1\tL", "start number out of range"), // 150 is not in the 10 km block
            ("E\t2\t50\t201\t1\tL", "start number out of range"),
            ("E\t2\t101\t201\t1\tXXL", "bad edit"),
            ("E\t2\t101\t201\t3\tL", "bad edit"),
            ("E\t2\t101\t201\t1", "bad edit"),
        ] {
            let mut bad = encode_header(&header(0));
            bad.extend(line(1, Event::Registered(reg(101, Race::Half, "Ana", "Petrović", "a@example.rs"))));
            bad.extend(checked(payload));
            assert_eq!(scan(&bad).verdict, Verdict::Foreign { line: 3, reason }, "{}", payload);
        }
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

    fn account(id: u32) -> Account {
        Account {
            id,
            username: "ana_90".to_string(),
            salt: "0".repeat(32),
            rounds: 600_000,
            hash: "a".repeat(64),
            jmbg: "0101990715557".to_string(),
            first: "Ana".to_string(),
            last: "Petrović".to_string(),
            email: format!("ana{}example.rs", '@'),
            created: 1_800_000_000,
        }
    }

    /// An account record takes its own sequence number between registrations and is read back
    /// field by field; a damaged one is refused like any other record.
    #[test]
    fn account_record_round_trip() {
        let mut bytes = encode_header(&header(0));
        bytes.extend(line(1, Event::Registered(reg(101, Race::Half, "Ana", "Petrović", "a@example.rs"))));
        bytes.extend(line(2, Event::AccountCreated(account(1))));
        bytes.extend(line(3, Event::Cancelled { num: 101, at: 1_800_000_600 }));
        let s = scan(&bytes);
        assert_eq!(s.verdict, Verdict::Clean);
        assert_eq!(s.records.len(), 3);
        match &s.records[1].event {
            Event::AccountCreated(a) => assert_eq!(a.journal_fields(), account(1).journal_fields()),
            other => panic!("expected an account, got {:?}", other),
        }
        let mut again = encode_header(&header(0));
        for r in &s.records {
            again.extend(encode_record(r));
        }
        assert_eq!(again, bytes);

        let tabbed = Account { first: "A\tna".to_string(), ..account(2) };
        assert!(encode_event(4, &Event::AccountCreated(tabbed)).is_err());
        let mut short = encode_header(&header(0));
        short.extend(checked("A\t1\t1\tana_90"));
        assert_eq!(scan(&short).verdict, Verdict::Foreign { line: 2, reason: "bad account" });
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

    /// Two damaged lines in the middle (lines 4 and 8): every other record comes back, and the
    /// two lost lines are named by line number, offset and length.
    #[test]
    fn lenient_scan_keeps_everything_intact() {
        let lines = sample_lines();
        let mut bytes = lines.concat();
        let start = |n: usize| lines[..n - 1].iter().map(|l| l.len()).sum::<usize>();
        for n in [4, 8] {
            bytes[start(n) + 2] ^= 0x01; // a digit of the seq: the checksum no longer matches
        }
        assert_eq!(scan(&bytes).verdict, Verdict::Damaged { line: 4 });
        let (head, records, lost) = scan_lenient(&bytes);
        assert_eq!(head, Some(header(0)));
        let kept: Vec<Vec<u8>> = records.iter().map(encode_record).collect();
        let expected: Vec<Vec<u8>> =
            lines.iter().enumerate().filter(|(i, _)| ![0, 3, 7].contains(i)).map(|(_, l)| l.clone()).collect();
        assert_eq!(kept, expected);
        assert_eq!(
            lost,
            [4, 8].map(|n| Lost { line: n, offset: start(n), len: lines[n - 1].len() })
        );
        // An intact journal loses nothing.
        let (_, records, lost) = scan_lenient(&lines.concat());
        assert_eq!((records.len(), lost.len()), (lines.len() - 1, 0));
    }

    #[test]
    fn lenient_scan_survives_every_single_bit_flip() {
        let lines = sample_lines();
        let bytes = lines.concat();
        let mut copy = bytes.clone();
        for bit in 0..bytes.len() * 8 {
            copy[bit / 8] ^= 1 << (bit % 8);
            let (head, records, lost) = scan_lenient(&copy);
            assert!(head.is_none() || head == Some(header(0)), "bit {}", bit);
            for r in &records {
                assert!(lines[1..].contains(&encode_record(r)), "bit {}", bit);
            }
            assert!(!lost.is_empty(), "bit {}", bit);
            copy[bit / 8] ^= 1 << (bit % 8);
        }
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
        let a = format!("R\t{}", reg(101, Race::Half, "Ana", "Petrović", "a@example.rs").journal_fields());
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

    /// A data folder of its own under the system temporary directory, empty.
    fn temp_folder(test: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("d2-journal-{}-{}", std::process::id(), test));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap(); // the temporary directory is writable
        crypto::init().unwrap(); // a new journal's id is random; every Linux has /dev/urandom
        dir
    }

    #[test]
    fn rewrite_keeps_version_and_next_numbers() {
        let dir = temp_folder("rewrite");
        let live = reg(102, Race::Half, "Bojan", "Ilić", "b@example.rs");
        let id = {
            let mut j = open(&dir).journal;
            j.append(&Event::Registered(reg(101, Race::Half, "Ana", "Petrović", "a@example.rs"))).unwrap();
            j.append(&Event::Registered(live.clone())).unwrap();
            j.append(&Event::AccountCreated(account(1))).unwrap();
            j.append(&Event::Cancelled { num: 101, at: 1_800_000_600 }).unwrap();
            let events = [Event::AccountCreated(account(1)), Event::Registered(live.clone())];
            j.rewrite(&events, [103, 201, 301]).unwrap();
            assert_eq!((j.seq(), j.records()), (4, 2));
            assert!(!dir.join(NEW_FILE_NAME).exists());
            j.id().to_string()
        };
        let opened = open(&dir);
        assert_eq!(opened.header, Header { id, base_seq: 4, next: [103, 201, 301] });
        let seqs: Vec<u64> = opened.records.iter().map(|r| r.seq).collect();
        assert_eq!(seqs, [4, 4]);
        match (&opened.records[0].event, &opened.records[1].event) {
            (Event::AccountCreated(a), Event::Registered(r)) => {
                assert_eq!(a.journal_fields(), account(1).journal_fields());
                assert_eq!(r.journal_fields(), live.journal_fields());
            }
            other => panic!("expected an account and a registration, got {:?}", other),
        }
        let mut j = opened.journal;
        assert_eq!(j.seq(), 4);
        assert_eq!(j.append(&Event::Cancelled { num: 102, at: 1_800_000_700 }).unwrap(), 5);
        // A second rewrite of a file that already starts with snapshot records.
        j.rewrite(&[Event::AccountCreated(account(1))], [103, 201, 301]).unwrap();
        drop(j);
        let opened = open(&dir);
        assert_eq!((opened.header.base_seq, opened.journal.seq(), opened.records.len()), (5, 5, 1));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn leftover_new_file_is_removed_at_open() {
        let dir = temp_folder("leftover");
        let journal = {
            let mut j = open(&dir).journal;
            j.append(&Event::Registered(reg(101, Race::Half, "Ana", "Petrović", "a@example.rs"))).unwrap();
            drop(j);
            std::fs::read(dir.join(FILE_NAME)).unwrap()
        };
        // What a crash in the middle of step 2 leaves: half a new journal next to the old one.
        std::fs::write(dir.join(NEW_FILE_NAME), &journal[..30]).unwrap();
        let opened = open(&dir);
        assert!(!dir.join(NEW_FILE_NAME).exists());
        assert_eq!((opened.records.len(), opened.journal.seq()), (1, 1));
        assert_eq!(std::fs::read(dir.join(FILE_NAME)).unwrap(), journal);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A snapshot may hold accounts and registrations; anything else with seq == base_seq is
    /// out of order.
    #[test]
    fn only_accounts_and_registrations_are_snapshot_records() {
        let mut bytes = encode_header(&header(3));
        bytes.extend(line(3, Event::AccountCreated(account(1))));
        bytes.extend(line(3, Event::Registered(reg(101, Race::Half, "Ana", "Petrović", "a@example.rs"))));
        assert_eq!(scan(&bytes).verdict, Verdict::Clean);
        bytes.extend(line(3, Event::Cancelled { num: 101, at: 1_800_000_600 }));
        assert_eq!(scan(&bytes).verdict, Verdict::Foreign { line: 4, reason: "sequence number out of order" });
    }

    #[test]
    fn number_outside_the_race_block_is_refused() {
        let mut bytes = encode_header(&header(0));
        bytes.extend(line(1, Event::Registered(reg(200, Race::Half, "Ana", "Petrović", "a@example.rs"))));
        let s = scan(&bytes);
        assert_eq!(s.verdict, Verdict::Foreign { line: 2, reason: "start number out of range" });
    }
}
