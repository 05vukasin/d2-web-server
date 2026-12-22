//! Application state: everything lives in memory, and every change is first written
//! to a journal on disk.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
use std::path::Path;
use std::sync::{Arc, Mutex, RwLock};

use crate::citizens::Citizens;
use crate::model::{Race, Registration, Shirt};
use crate::{crypto, date, jmbg};

/// A request refused by a business rule: HTTP status and a short code.
/// The front end turns the code into a message for the visitor.
pub struct Rejection(pub u16, pub &'static str);

/// The finished response body for `GET /api/state`. It is rebuilt only when something
/// changes, and all readers share the same bytes (Arc): no copying, no work per request.
pub struct Snapshot {
    pub json: Arc<[u8]>,
    pub etag: String,
}

struct State {
    regs: Vec<Registration>,
    /// Next free start number per race. Numbers are never reused.
    next: [u16; 3],
}

pub struct App {
    /// JMBG -> (first name, last name). Read-only, so it needs no lock.
    citizens: Citizens,
    state: RwLock<State>,
    snapshot: RwLock<Snapshot>,
    journal: Mutex<File>,
}

pub struct NewRegistration<'a> {
    pub name: &'a str,
    pub jmbg: &'a str,
    pub email: &'a str,
    pub race: Race,
    pub shirt: Shirt,
}

impl App {
    /// Loads the citizens, then replays the journal line by line to rebuild the state.
    pub fn open(dir: &str) -> io::Result<App> {
        let dir = Path::new(dir);
        fs::create_dir_all(dir)?;

        let citizens = Citizens::open(dir)?;

        let path = dir.join("registrations.log");
        let mut state = State { regs: Vec::new(), next: Race::ALL.map(Race::first_number) };
        if path.exists() {
            for line in BufReader::new(File::open(&path)?).lines() {
                let line = line?;
                let f: Vec<&str> = line.split('\t').collect();
                match f[0] {
                    // R = registered, C = cancelled
                    "R" => {
                        if let Some(reg) = Registration::from_journal(&f[1..]) {
                            state.apply_add(reg);
                        }
                    }
                    "C" => {
                        if let Some(num) = f.get(1).and_then(|n| n.parse().ok()) {
                            state.regs.retain(|r| r.num != num);
                        }
                    }
                    _ => {} // a half-written last line after a crash: skip it
                }
            }
        }
        let (extra, big) = citizens.counts();
        println!(
            "Citizens: {} from citizens.csv, {} from citizens.bin. Registrations: {}",
            extra,
            big,
            state.regs.len()
        );

        let journal = OpenOptions::new().create(true).append(true).open(&path)?;
        let snapshot = RwLock::new(state.snapshot());
        Ok(App { citizens, state: RwLock::new(state), snapshot, journal: Mutex::new(journal) })
    }

    /// The most frequent call in the whole server: it only copies two pointers.
    pub fn snapshot(&self) -> (Arc<[u8]>, String) {
        let s = self.snapshot.read().unwrap();
        (Arc::clone(&s.json), s.etag.clone())
    }

    /// A change goes to disk first (fsync) and only then takes effect.
    fn log(&self, line: &str) -> io::Result<()> {
        let mut f = self.journal.lock().unwrap();
        writeln!(f, "{}", line)?;
        f.sync_data()
    }

    /// A new registration. Returns it together with the secret token, which the server does not keep.
    pub fn register(&self, new: NewRegistration) -> Result<(Registration, String), Rejection> {
        let now = date::now();

        // 1) Checks that do not depend on the state need no lock.
        let jmbg = new.jmbg.trim();
        if jmbg::birth_date(jmbg).is_none() {
            return Err(Rejection(400, "bad_jmbg"));
        }
        let email = new.email.trim();
        if !valid_email(email) {
            return Err(Rejection(400, "bad_email"));
        }
        let Some((first, last)) = self.citizens.lookup(jmbg) else {
            return Err(Rejection(403, "unknown_citizen"));
        };
        let typed = new.name.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
        if typed != format!("{} {}", first, last).to_lowercase() {
            return Err(Rejection(403, "name_mismatch"));
        }
        if !new.race.is_open(now) {
            return Err(Rejection(409, "closed"));
        }

        // 2) One lock covers both the check and the write, so two clients
        //    can never take the same last place.
        let mut state = self.state.write().unwrap();
        if state.taken(new.race) >= new.race.capacity() {
            return Err(Rejection(409, "full"));
        }
        if state.regs.iter().any(|r| r.jmbg == jmbg && r.race.day() == new.race.day()) {
            return Err(Rejection(409, "day_taken"));
        }

        let token = crypto::random_hex(16);
        let reg = Registration {
            num: state.next[new.race.idx()],
            race: new.race,
            shirt: new.shirt,
            jmbg: jmbg.to_string(),
            first,
            last,
            email: email.to_string(),
            created: now,
            token_hash: crypto::sha256_hex(token.as_bytes()),
            pay_ref: crypto::random_hex(4).to_uppercase(),
        };

        if self.log(&reg.to_journal()).is_err() {
            return Err(Rejection(500, "storage"));
        }
        state.apply_add(reg.clone());
        *self.snapshot.write().unwrap() = state.snapshot();
        Ok((reg, token))
    }

    /// Cancelling needs the right token and is allowed until 48 hours before the start.
    pub fn cancel(&self, num: u16, token: &str) -> Result<(), Rejection> {
        let hash = crypto::sha256_hex(token.as_bytes());
        let mut state = self.state.write().unwrap();
        let reg = match state.regs.iter().find(|r| r.num == num) {
            Some(r) if crypto::same(&r.token_hash, &hash) => r,
            _ => return Err(Rejection(403, "bad_code")),
        };
        if !reg.race.is_open(date::now()) {
            return Err(Rejection(409, "cancel_closed"));
        }
        if self.log(&format!("C\t{}", num)).is_err() {
            return Err(Rejection(500, "storage"));
        }
        state.regs.retain(|r| r.num != num);
        *self.snapshot.write().unwrap() = state.snapshot();
        Ok(())
    }

    /// Registrations for which the client holds a valid token (from its cookies).
    pub fn mine(&self, tokens: &[(u16, &str)]) -> Vec<Registration> {
        let state = self.state.read().unwrap();
        tokens
            .iter()
            .filter_map(|(num, token)| {
                let hash = crypto::sha256_hex(token.as_bytes());
                state.regs.iter().find(|r| r.num == *num && crypto::same(&r.token_hash, &hash)).cloned()
            })
            .collect()
    }

    /// All registrations of one person, found by JMBG and e-mail.
    pub fn by_person(&self, jmbg: &str, email: &str) -> Vec<Registration> {
        let state = self.state.read().unwrap();
        state
            .regs
            .iter()
            .filter(|r| r.jmbg == jmbg && r.email.eq_ignore_ascii_case(email))
            .cloned()
            .collect()
    }
}

impl State {
    fn taken(&self, race: Race) -> usize {
        self.regs.iter().filter(|r| r.race == race).count()
    }

    fn apply_add(&mut self, reg: Registration) {
        let i = reg.race.idx();
        self.next[i] = self.next[i].max(reg.num + 1);
        self.regs.push(reg);
    }

    /// The public view: races and the start list (number, name, race). No JMBG, no e-mail.
    fn snapshot(&self) -> Snapshot {
        let races: Vec<String> = Race::ALL
            .iter()
            .map(|r| {
                let (y, m, d, h, min) = r.start_local();
                format!(
                    r#"{{"km":"{}","start":{},"local":"{:04}-{:02}-{:02}T{:02}:{:02}","capacity":{},"taken":{}}}"#,
                    r.km(),
                    r.start(),
                    y,
                    m,
                    d,
                    h,
                    min,
                    r.capacity(),
                    self.taken(*r)
                )
            })
            .collect();
        let list: Vec<String> = self
            .regs
            .iter()
            .map(|r| format!(r#"[{},"{}",{}]"#, r.num, json_escape(&r.full_name()), r.race.idx()))
            .collect();
        let json = format!(r#"{{"races":[{}],"list":[{}]}}"#, races.join(","), list.join(","));
        let etag = format!("\"{}\"", &crypto::sha256_hex(json.as_bytes())[..16]);
        Snapshot { json: json.into_bytes().into(), etag }
    }
}

pub fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

fn valid_email(e: &str) -> bool {
    if e.len() > 254 || e.contains(char::is_whitespace) {
        return false;
    }
    match e.split_once('@') {
        Some((local, domain)) => {
            !local.is_empty()
                && !domain.contains('@')
                && domain.split('.').count() >= 2
                && domain.split('.').all(|part| !part.is_empty())
        }
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn email_validation() {
        assert!(valid_email("ana@example.rs"));
        assert!(!valid_email("ana@example"));
        assert!(!valid_email("ana@@example.rs"));
        assert!(!valid_email("@example.rs"));
        assert!(!valid_email("ana petrovic@example.rs"));
    }

    #[test]
    fn json_escaping() {
        assert_eq!(json_escape("a\"b\\c\nd"), "a\\\"b\\\\c\\nd");
    }
}
