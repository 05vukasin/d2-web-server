//! Application state: everything lives in memory, and every change is first written
//! to a journal on disk.

use std::fs;
use std::io;
use std::path::Path;
use std::sync::{Mutex, RwLock};

use crate::accounts::{self, Account};
use crate::citizens::Citizens;
use crate::journal::{Event, Journal, Opened};
use crate::model::{Race, Registration, Shirt};
use crate::prepared::{Entry, Published, Set, Wire};
use crate::sessions::Sessions;
use crate::{assets, crypto, date, jmbg};

/// A request refused by a business rule: HTTP status and a short code.
/// The front end turns the code into a message for the visitor.
pub struct Rejection(pub u16, pub &'static str);

struct State {
    regs: Vec<Registration>,
    /// Where the search for the next start number begins, per race. Numbers go up inside the
    /// race's block of 99 and wrap to its start; `next_number` skips numbers still in use.
    next: [u16; 3],
    /// User accounts, in the order they were made; ids go up by one. Never in the public state.
    accounts: Vec<Account>,
}

pub struct App {
    /// JMBG -> (first name, last name). Read-only, so it needs no lock.
    citizens: Citizens,
    state: RwLock<State>,
    /// The finished responses for the hot routes (`/`, `/api/state`). Rebuilt only
    /// when the state changes; every worker reads it without writing to shared memory.
    pub published: Published,
    /// Every caller of `log` already holds the state write lock, so this mutex is never
    /// contended. It is here only because it lets `App` hand out `&mut Journal` through `&self`.
    journal: Mutex<Journal>,
    /// Who is logged in. Only in memory: a restart ends every session.
    sessions: Sessions,
    /// Held while a password is hashed, so at most one hash runs at a time. A hash costs a few
    /// hundred milliseconds of CPU on purpose; without this, a burst of log-ins could keep every
    /// core busy. It is never held together with the state lock, so registrations and the
    /// public state never wait for a hash.
    hash_gate: Mutex<()>,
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
        let mut state = State { regs: Vec::new(), next: header.next, accounts: Vec::new() };
        for record in &records {
            state.apply(&record.event);
        }
        let (extra, big) = citizens.counts();
        println!(
            "Citizens: {} from citizens.csv, {} from citizens.bin. Journal {}: version {}, {} registrations, {} accounts",
            extra,
            big,
            journal.id(),
            journal.seq(),
            state.regs.len(),
            state.accounts.len()
        );

        let published = Published::new(prepare(&state, journal.seq()));
        Ok(App {
            citizens,
            state: RwLock::new(state),
            published,
            journal: Mutex::new(journal),
            sessions: Sessions::new(),
            hash_gate: Mutex::new(()),
        })
    }

    /// A change goes to disk first (one write, then fdatasync) and only then takes effect.
    /// Returns the change's sequence number, the new version of the state.
    fn log(&self, event: &Event) -> io::Result<u64> {
        // `append` never panics, so the mutex cannot be poisoned.
        self.journal.lock().unwrap().append(event)
    }

    /// Every accepted change takes this path: the journal, then `State::apply`, then the prepared
    /// responses of the new version. The caller holds the state write lock, so two changes reach
    /// all three in the order they happened, and a client that got its answer sees the new state
    /// on its next request. If the journal write fails, nothing changes.
    fn commit(&self, state: &mut State, event: &Event) -> io::Result<()> {
        let version = self.log(event)?;
        state.apply(event);
        self.published.publish(prepare(state, version));
        Ok(())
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
        let (first, last) = self.check_citizen(jmbg, new.name)?;
        if !new.race.is_open(now) {
            return Err(Rejection(409, "closed"));
        }

        // The random secrets are made before the lock, so a failure here cannot happen while it is held.
        let (Ok(token), Ok(pay_ref)) = (crypto::random_hex(16), crypto::random_hex(4)) else {
            return Err(Rejection(500, "storage"));
        };

        let reg = Registration {
            num: 0, // chosen by `add`, under the lock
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
        Ok((self.add(reg)?, token))
    }

    /// The person behind a JMBG, if the typed name is theirs: (first name, last name) as the
    /// citizens database spells them. Case and extra spaces in the typed name do not matter.
    fn check_citizen(&self, jmbg: &str, typed: &str) -> Result<(String, String), Rejection> {
        let Some((first, last)) = self.citizens.lookup(jmbg) else {
            return Err(Rejection(403, "unknown_citizen"));
        };
        let typed = typed.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
        if typed != format!("{} {}", first, last).to_lowercase() {
            return Err(Rejection(403, "name_mismatch"));
        }
        Ok((first, last))
    }

    /// The part of registering that needs the state: a free place, the one-race-per-day rule and
    /// a start number. One write lock covers both the checks and the write, so two clients can
    /// never take the same last place. `reg` is complete except for its number.
    fn add(&self, mut reg: Registration) -> Result<Registration, Rejection> {
        let mut state = self.state.write().unwrap();
        if state.taken(reg.race) >= reg.race.capacity() {
            return Err(Rejection(409, "full"));
        }
        if state.regs.iter().any(|r| r.jmbg == reg.jmbg && r.race.day() == reg.race.day()) {
            return Err(Rejection(409, "day_taken"));
        }
        reg.num = state.next_number(reg.race);
        if self.commit(&mut state, &Event::Registered(reg.clone())).is_err() {
            return Err(Rejection(500, "storage"));
        }
        Ok(reg)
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
        if self.commit(&mut state, &Event::Cancelled { num, at: date::now() }).is_err() {
            return Err(Rejection(500, "storage"));
        }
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

    // ---------------------------------------------------------------------------------------
    // Accounts and sessions

    /// Sign-up. On success the account is in the journal and the user is logged in: the answer
    /// carries the new session's token. The checks come in the order the API documents them.
    pub fn create_account(
        &self,
        username: &str,
        password: &str,
        name: &str,
        jmbg: &str,
        email: &str,
    ) -> Result<(Account, String), Rejection> {
        // 1) Checks that need no lock.
        let Some(username) = accounts::normal_username(username) else {
            return Err(Rejection(400, "bad_username"));
        };
        if !accounts::valid_password(password) {
            return Err(Rejection(400, "bad_password"));
        }
        let jmbg = jmbg.trim();
        if jmbg::birth_date(jmbg).is_none() {
            return Err(Rejection(400, "bad_jmbg"));
        }
        let email = email.trim();
        if !valid_email(email) {
            return Err(Rejection(400, "bad_email"));
        }
        let (first, last) = self.check_citizen(jmbg, name)?;

        // 2) A quick look under the read lock: a taken username or JMBG is refused before we
        //    spend a password hash on it. This is only an early answer; step 4 decides.
        self.state.read().unwrap().can_add_account(&username, jmbg)?;

        // 3) The expensive part, with no state lock held: everybody else keeps registering
        //    and reading the state while this runs.
        let Ok(salt) = crypto::random_hex(16) else {
            return Err(Rejection(500, "storage"));
        };
        let hash = {
            let _gate = self.hash_gate.lock().unwrap(); // hashing cannot panic, so never poisoned
            accounts::hash_password(password, &salt, accounts::PBKDF2_ROUNDS)
        };

        // 4) The write lock covers the final checks and the write together, so of two sign-ups
        //    for one username (or one JMBG) arriving at the same moment exactly one wins.
        let mut state = self.state.write().unwrap();
        state.can_add_account(&username, jmbg)?;
        let account = Account {
            id: state.accounts.last().map_or(1, |a| a.id + 1),
            username,
            salt,
            rounds: accounts::PBKDF2_ROUNDS,
            hash,
            jmbg: jmbg.to_string(),
            first,
            last,
            email: email.to_string(),
            created: date::now(),
        };
        if self.commit(&mut state, &Event::AccountCreated(account.clone())).is_err() {
            return Err(Rejection(500, "storage"));
        }
        drop(state);
        // The account is stored. If no session can be made (no random bytes), the user can
        // still log in a moment later.
        let Ok(token) = self.sessions.create(account.id, date::now()) else {
            return Err(Rejection(500, "storage"));
        };
        Ok((account, token))
    }

    /// Log-in. An unknown username and a wrong password give the same answer after the same
    /// work (one full password hash), so the answer and its timing do not tell which usernames
    /// exist.
    pub fn login(&self, username: &str, password: &str) -> Result<(Account, String), Rejection> {
        // Copy the account out, so no lock is held while hashing. A username that cannot exist
        // (wrong format) is treated exactly like an unknown one.
        let found = accounts::normal_username(username).and_then(|name| {
            let state = self.state.read().unwrap();
            state.accounts.iter().find(|a| a.username == name).cloned()
        });
        // Without an account we hash against a made-up one that no password matches: its stored
        // hash (64 zeros) is not a real PBKDF2 result we could ever produce.
        let account = found.clone().unwrap_or_else(|| Account {
            id: 0,
            username: String::new(),
            salt: "0".repeat(32),
            rounds: accounts::PBKDF2_ROUNDS,
            hash: "0".repeat(64),
            jmbg: String::new(),
            first: String::new(),
            last: String::new(),
            email: String::new(),
            created: 0,
        });
        // A password longer than any valid one is not hashed as it is (sign-up would never have
        // accepted it), but the same amount of work is still done.
        let typed = if accounts::valid_password(password) { password } else { "" };
        let matches = {
            let _gate = self.hash_gate.lock().unwrap(); // hashing cannot panic, so never poisoned
            accounts::password_matches(&account, typed)
        };
        match found {
            Some(account) if matches && typed == password => {
                let Ok(token) = self.sessions.create(account.id, date::now()) else {
                    return Err(Rejection(500, "storage"));
                };
                Ok((account, token))
            }
            _ => Err(Rejection(403, "bad_login")),
        }
    }

    /// The account a session token belongs to, if the session is live.
    pub fn account_for(&self, token: &str) -> Option<Account> {
        let id = self.sessions.account(token, date::now())?;
        let state = self.state.read().unwrap();
        state.accounts.iter().find(|a| a.id == id).cloned()
    }

    /// Ends a session. An unknown token is ignored.
    pub fn logout(&self, token: &str) {
        self.sessions.end(token);
    }

    /// Registration for a logged-in user: only race and shirt are chosen; the JMBG, the name and
    /// the e-mail come from the account. There is no cancellation token (`token_hash` is `-`,
    /// which no token hashes to): the account itself is the proof of ownership.
    pub fn register_for_account(&self, account: &Account, race: Race, shirt: Shirt) -> Result<Registration, Rejection> {
        let now = date::now();
        if !race.is_open(now) {
            return Err(Rejection(409, "closed"));
        }
        let Ok(pay_ref) = crypto::random_hex(4) else {
            return Err(Rejection(500, "storage"));
        };
        self.add(Registration {
            num: 0, // chosen by `add`, under the lock
            race,
            shirt,
            jmbg: account.jmbg.clone(),
            first: account.first.clone(),
            last: account.last.clone(),
            email: account.email.clone(),
            created: now,
            token_hash: "-".to_string(),
            pay_ref: pay_ref.to_uppercase(),
        })
    }

    /// Every registration the account owns (`Account::owns`), including ones made before the
    /// account existed under the same JMBG and e-mail.
    pub fn owned_by(&self, account: &Account) -> Vec<Registration> {
        let state = self.state.read().unwrap();
        state.regs.iter().filter(|r| account.owns(r)).cloned().collect()
    }
}

impl State {
    /// Whether one more account with this username and JMBG may be added. Called twice by
    /// `create_account`: first under the read lock, then again under the write lock.
    fn can_add_account(&self, username: &str, jmbg: &str) -> Result<(), Rejection> {
        if self.accounts.iter().any(|a| a.username == username) {
            return Err(Rejection(409, "username_taken"));
        }
        if self.accounts.iter().any(|a| a.jmbg == jmbg) {
            return Err(Rejection(409, "jmbg_taken"));
        }
        if self.accounts.len() >= accounts::MAX_ACCOUNTS {
            return Err(Rejection(503, "accounts_full"));
        }
        Ok(())
    }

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
            // Nothing public changes; the account only becomes known to `login`.
            Event::AccountCreated(account) => self.accounts.push(account.clone()),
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
/// change that reached the journal. `version` is the journal's sequence number after that change
/// (`Journal::seq`), the one version number of the state; the set carries it. Another topic that
/// wants a response built once per state adds its one line here.
fn prepare(state: &State, version: u64) -> Set {
    let mut set = Set::new();
    set.version = version;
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
        let mut state = State { regs: Vec::new(), next: Race::ALL.map(Race::first_number), accounts: Vec::new() };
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

    /// The version of the set every worker would serve right now.
    fn published_version(app: &App) -> u64 {
        let published = &app.published;
        crate::prepared::Reader::new(published).current(published).version
    }

    /// Changes go through `commit`, the path `register` and `cancel` take, so the test does not
    /// depend on today's date (both refuse once the races have closed).
    #[test]
    fn replay_reaches_the_same_version() {
        let dir = std::env::temp_dir().join(format!("d2-store-{}-replay", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        crypto::init().unwrap(); // a new journal's id is random; every Linux has /dev/urandom
        let path = dir.to_str().unwrap(); // temp_dir is valid UTF-8 here

        let named = |num, race, first: &str| Registration { first: first.to_string(), ..reg(num, race) };
        let (version, json, next) = {
            let app = App::open(path).unwrap();
            assert_eq!(published_version(&app), 0);
            let mut state = app.state.write().unwrap();
            for event in [
                Event::Registered(named(101, Race::Half, "Ana")),
                Event::Registered(named(102, Race::Half, "Bojan")),
                Event::Registered(named(201, Race::Ten, "Vesna")),
                Event::Cancelled { num: 102, at: 1_800_000_000 },
            ] {
                app.commit(&mut state, &event).unwrap();
            }
            let version = app.journal.lock().unwrap().seq();
            assert_eq!(version, 4, "one version per accepted change");
            let snapshot = (version, state.public_json().0, state.next);
            drop(state);
            assert_eq!(published_version(&app), version, "the published set carries the new version");
            snapshot
            // `app` is dropped here: the journal closes and the folder is free for the next open.
        };

        let app = App::open(path).unwrap();
        assert_eq!(app.journal.lock().unwrap().seq(), version);
        assert_eq!(published_version(&app), version);
        let state = app.state.read().unwrap();
        assert_eq!(state.public_json().0, json, "same list after the restart");
        assert!(json.contains("Ana") && json.contains("Vesna") && !json.contains("Bojan"));
        assert_eq!(state.next, next, "start numbers continue where they stopped");
        drop(state);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn json_escaping() {
        assert_eq!(json_escape("a\"b\\c\nd"), "a\\\"b\\\\c\\nd");
    }
}
