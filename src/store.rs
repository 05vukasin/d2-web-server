//! Application state: everything lives in memory, and every change is first written
//! to a journal on disk.

use std::fs;
use std::io;
use std::path::Path;
use std::sync::{Mutex, RwLock};

use crate::citizens::Citizens;
use crate::journal::{Event, Journal, Opened};
use crate::model::{Race, Registration, Shirt};
use crate::prepared::{Entry, Published, Set, Wire};
use crate::{assets, crypto, date, jmbg};

/// A request refused by a business rule: HTTP status and a short code.
/// The front end turns the code into a message for the visitor.
pub struct Rejection(pub u16, pub &'static str);

struct State {
    regs: Vec<Registration>,
    /// Where the search for the next start number begins, per race. Numbers go up inside the
    /// race's block of 99 and wrap to its start; `next_number` skips numbers still in use.
    next: [u16; 3],
}

pub struct App {
    /// JMBG -> (first name, last name). Read-only, so it needs no lock.
    citizens: Citizens,
    state: RwLock<State>,
    /// The finished responses for the hot routes (`/`, `/api/state`, `/qr.js`). Rebuilt only
    /// when the state changes; every worker reads it without writing to shared memory.
    pub published: Published,
    /// Every caller of `log` already holds the state write lock, so this mutex is never
    /// contended. It is here only because it lets `App` hand out `&mut Journal` through `&self`.
    journal: Mutex<Journal>,
}

pub struct NewRegistration<'a> {
    pub name: &'a str,
    pub jmbg: &'a str,
    pub email: &'a str,
    pub race: Race,
    pub shirt: Shirt,
}

impl App {
    /// Loads the citizens, then opens the journal (repairing an unfinished last record) and
    /// replays it record by record to rebuild the state. A damaged or foreign journal fails with
    /// ErrorKind::InvalidData, and `main` refuses to start.
    pub fn open(dir: &str) -> io::Result<App> {
        let dir = Path::new(dir);
        fs::create_dir_all(dir)?;

        let citizens = Citizens::open(dir)?;

        let Opened { journal, header, records } = Journal::open(dir)?;
        let mut state = State { regs: Vec::new(), next: header.next };
        for record in &records {
            state.apply(&record.event);
        }
        let (extra, big) = citizens.counts();
        println!(
            "Citizens: {} from citizens.csv, {} from citizens.bin. Journal {}: version {}, {} registrations",
            extra,
            big,
            journal.id(),
            journal.seq(),
            state.regs.len()
        );

        let published = Published::new(prepare(&state));
        Ok(App { citizens, state: RwLock::new(state), published, journal: Mutex::new(journal) })
    }

    /// A change goes to disk first (one write, then fdatasync) and only then takes effect.
    /// Returns the change's sequence number, the new version of the state.
    fn log(&self, event: &Event) -> io::Result<u64> {
        // `append` never panics, so the mutex cannot be poisoned.
        self.journal.lock().unwrap().append(event)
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

        // The random secrets are made before the lock, so a failure here cannot happen while it is held.
        let (Ok(token), Ok(pay_ref)) = (crypto::random_hex(16), crypto::random_hex(4)) else {
            return Err(Rejection(500, "storage"));
        };

        // 2) One lock covers both the check and the write, so two clients
        //    can never take the same last place.
        let mut state = self.state.write().unwrap();
        if state.taken(new.race) >= new.race.capacity() {
            return Err(Rejection(409, "full"));
        }
        if state.regs.iter().any(|r| r.jmbg == jmbg && r.race.day() == new.race.day()) {
            return Err(Rejection(409, "day_taken"));
        }

        let reg = Registration {
            num: state.next_number(new.race),
            race: new.race,
            shirt: new.shirt,
            jmbg: jmbg.to_string(),
            first,
            last,
            email: email.to_string(),
            created: now,
            token_hash: crypto::sha256_hex(token.as_bytes()),
            pay_ref: pay_ref.to_uppercase(),
        };

        let event = Event::Registered(reg.clone());
        if self.log(&event).is_err() {
            return Err(Rejection(500, "storage"));
        }
        state.apply(&event);
        // Still under the state write lock: two changes publish in the order they happened, and
        // a client that got its answer sees the new state on its next request.
        self.published.publish(prepare(&state));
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
        let event = Event::Cancelled { num, at: date::now() };
        if self.log(&event).is_err() {
            return Err(Rejection(500, "storage"));
        }
        state.apply(&event);
        // Still under the state write lock: two changes publish in the order they happened, and
        // a client that got its answer sees the new state on its next request.
        self.published.publish(prepare(&state));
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

    /// The first number from the counter on, inside the race's block, that no live
    /// registration holds. It always ends: a race has fewer than 99 places, so at most
    /// 98 numbers of the block can be in use.
    fn next_number(&self, race: Race) -> u16 {
        let mut num = self.next[race.idx()];
        while self.regs.iter().any(|r| r.num == num) {
            num = after(race, num);
        }
        num
    }

    /// The only function that changes the state, for the replay at start and for live requests
    /// alike: the state after a restart is therefore exactly the state before it.
    fn apply(&mut self, event: &Event) {
        match event {
            Event::Registered(reg) => self.apply_add(reg.clone()),
            Event::Cancelled { num, .. } => self.regs.retain(|r| r.num != *num),
        }
    }

    /// The counter moves to the number after the one just used, so replaying the journal
    /// at start-up leaves it exactly where the running server had it.
    fn apply_add(&mut self, reg: Registration) {
        self.next[reg.race.idx()] = after(reg.race, reg.num);
        self.regs.push(reg);
    }

    /// The public view: races and the start list (number, name, race). No JMBG, no e-mail.
    /// Returns the JSON and its ETag (quotes included).
    fn public_json(&self) -> (String, String) {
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
        let mut json = format!(r#"{{"races":[{}],"list":[{}]"#, races.join(","), list.join(","));
        // Only when the clock is shifted for testing (FAKE_NOW): the page adds it to its own clock.
        if date::shift() != 0 {
            json.push_str(&format!(r#","skew":{}"#, date::shift()));
        }
        json.push('}');
        let etag = format!("\"{}\"", &crypto::sha256_hex(json.as_bytes())[..16]);
        (json, etag)
    }
}

/// Every prepared response that belongs to this state. Called once at start and after every
/// change that reached the journal. Another topic that wants a response built once per state
/// adds its one line here.
fn prepare(state: &State) -> Set {
    let mut set = Set::new();
    assets::add_prepared(&mut set);

    let (json, etag) = state.public_json();
    let ok = Wire::build(
        200,
        &[("Content-Type", "application/json; charset=utf-8"), ("ETag", &etag), ("Cache-Control", "no-cache")],
        json.as_bytes(),
    );
    let not_modified = Wire::build(304, &[("ETag", &etag)], b"");
    set.add("/api/state", Entry::new(ok).with_validator(&etag, not_modified));
    set
}

/// The start number after `num` in the race's block: 102 after 101, 101 after 199.
fn after(race: Race, num: u16) -> u16 {
    if num >= race.last_number() { race.first_number() } else { num + 1 }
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

pub fn valid_email(e: &str) -> bool {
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

    fn reg(num: u16, race: Race) -> Registration {
        Registration {
            num,
            race,
            shirt: Shirt::M,
            jmbg: String::new(),
            first: String::new(),
            last: String::new(),
            email: String::new(),
            created: 0,
            token_hash: String::new(),
            pay_ref: String::new(),
        }
    }

    #[test]
    fn start_numbers_wrap_and_skip_live_ones() {
        let mut state = State { regs: Vec::new(), next: Race::ALL.map(Race::first_number) };
        state.next[Race::Half.idx()] = 199;
        assert_eq!(state.next_number(Race::Half), 199);
        state.apply_add(reg(199, Race::Half));
        assert_eq!(state.next_number(Race::Half), 101);
        state.apply_add(reg(101, Race::Half));
        assert_eq!(state.next_number(Race::Half), 102);
        // 101 is still live: a counter that wrapped back to it skips it.
        state.next[Race::Half.idx()] = 101;
        assert_eq!(state.next_number(Race::Half), 102);
        // The other races keep their own blocks.
        assert_eq!(state.next_number(Race::Ten), 201);
    }

    #[test]
    fn json_escaping() {
        assert_eq!(json_escape("a\"b\\c\nd"), "a\\\"b\\\\c\\nd");
    }
}
