//! Application state: everything lives in memory, and every change is first written
//! to a journal on disk.

use std::collections::VecDeque;
use std::fs;
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, RwLock};

use crate::accounts::{self, Account};
use crate::citizens::Citizens;
use crate::journal::{self, Event, Header, Journal, Opened, Verdict};
use crate::model::{self, Race, Registration, Shirt, VIP_PLACES};
use crate::prepared::{Entry, Published, Set, Wire};
use crate::sessions::Sessions;
use crate::{assets, crypto, date, jmbg, limit, wire};

/// A request refused by a business rule: HTTP status and a short code.
/// The front end turns the code into a message for the visitor.
#[derive(Debug)]
pub struct Rejection(pub u16, pub &'static str);

/// While running, the journal is rewritten to its live content (`State::to_events`) as soon as it
/// holds this many records more than that. At rest it therefore holds at most live + 255 records
/// and the header; at start it is rewritten after any dead record at all.
const COMPACT_AFTER: usize = 256;

/// How many changes back a client can be answered with only what changed (`GET /s/<N>`). A page
/// asks every few seconds, so it is rarely more than a few changes behind; one further back gets
/// the full state, which is never longer than the changes it replaces.
const LOG: usize = 32;

struct State {
    regs: Vec<Registration>,
    /// Where the search for the next start number begins, per race. Numbers go up inside the
    /// race's block of 99 and wrap to its start; `next_number` skips numbers still in use.
    next: [u16; 3],
    /// User accounts, in the order they were made; ids go up by one. Never in the public state.
    accounts: Vec<Account>,
    /// The public records (`wire::put`, `wire::remove`) of the last `LOG` changes, oldest first,
    /// one entry per journal record; the last is the change that made the current version. An
    /// entry is empty when its change touched nothing public (an account, a shirt-only edit).
    /// `prepare` answers "what changed since N?" from it.
    recent: VecDeque<Vec<u8>>,
}

pub struct App {
    /// JMBG -> (first name, last name). Read-only, so it needs no lock.
    citizens: Citizens,
    state: RwLock<State>,
    /// The finished responses for the hot routes (`/`, `/api/state`). Rebuilt only
    /// when the state changes; every loop reads it without writing to shared memory.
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
    /// `model::final_at`, the moment the last race closes: from then on nothing public can
    /// change (docs/STATE-PROTOCOL.md, "The final state").
    final_at: i64,
    /// Set once the published set is the final one (`Set::is_final`), by `close_if_due` or by
    /// `commit`, always under the state write lock, and never cleared. While it is set `commit`
    /// refuses every public change, so no answer can contradict a FINAL already sent.
    finished: AtomicBool,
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

        let Opened { mut journal, header, records } = Journal::open(dir)?;
        let mut state =
            State { regs: Vec::new(), next: header.next, accounts: Vec::new(), recent: VecDeque::new() };
        for record in &records {
            state.apply(&record.event);
            // A snapshot record (written by a rewrite, seq == base_seq) moved a counter as a new
            // registration does, to the number after its own. The counters had moved further,
            // past numbers of registrations that were cancelled and are no longer in the file:
            // the header holds where they stood.
            if record.seq == header.base_seq {
                state.next = header.next;
                // Nor is it a change: it is the state of version base_seq, without the history
                // that led to it. Only the records after the snapshot are changes a client can be
                // told about, so a version before base_seq gets the full state.
                state.recent.clear();
            }
        }
        // After any restart the file holds only the header and the live content. An error before
        // the rename leaves the old journal, complete and in use, so the server still starts
        // (on a full disk, for instance); an error after it closes the journal, and a journal
        // that refuses every change is better found out now than at the first registration.
        if journal.records() > state.live() {
            if let Err(e) = journal.rewrite(&state.to_events(), state.next) {
                if journal.failed() {
                    return Err(e);
                }
            }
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

        let final_at = model::final_at();
        let set = prepare(&state, journal.seq(), date::now() >= final_at);
        let finished = AtomicBool::new(set.is_final);
        let published = Published::new(set);
        Ok(App {
            citizens,
            state: RwLock::new(state),
            published,
            journal: Mutex::new(journal),
            sessions: Sessions::new(),
            hash_gate: Mutex::new(()),
            final_at,
            finished,
        })
    }

    /// True once the final state is published. One atomic read.
    pub fn is_final(&self) -> bool {
        self.finished.load(Ordering::SeqCst)
    }

    /// `model::final_at`, for the timer of the event loop that watches for it.
    pub fn final_at(&self) -> i64 {
        self.final_at
    }

    /// The state becomes final because the clock passes `final_at`, not because a request
    /// arrives, so loop 0 calls this from its timer (`Loop::turn`, src/event_loop.rs). The first
    /// call at or after `final_at` republishes the prepared set of the same version, now with the
    /// FINAL flag and a day of caching; every other call returns at once. Returns whether it
    /// published.
    ///
    /// Exactly once, however many threads call it: the flag is read again under the state write
    /// lock, the lock every change holds, so a change and this republishing never overlap, and a
    /// change that waited for the lock finds the flag set and is refused (`commit`).
    pub fn close_if_due(&self, now: i64) -> bool {
        if self.is_final() || now < self.final_at {
            return false;
        }
        // A poisoned lock stops the server anyway (`helpers::stop_if_poisoned`); the loop must
        // not panic here.
        let Ok(state) = self.state.write() else { return false };
        if self.is_final() {
            return false;
        }
        let version = self.journal.lock().unwrap().seq(); // `append` and `rewrite` never panic: never poisoned
        self.published.publish(prepare(&state, version, true));
        self.finished.store(true, Ordering::SeqCst);
        true
    }

    /// True when a thread panicked while holding one of our locks. The data behind a poisoned
    /// lock may be half-updated, so the caller must stop the process, not serve from it
    /// (`helpers::stop_if_poisoned`). Every lock the server takes while serving is here: the state,
    /// the journal, the password-hash gate, the sessions and the current set of prepared
    /// responses. (The limiter and the connection table hold no lock.) A lock added to `App`
    /// later joins this list.
    pub fn poisoned(&self) -> bool {
        self.state.is_poisoned()
            || self.journal.is_poisoned()
            || self.hash_gate.is_poisoned()
            || self.sessions.poisoned()
            || self.published.poisoned()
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
    ///
    /// The server-wide limit of changes (`limit::allow_change`, src/limit.rs) is asked here,
    /// immediately before the journal write, so it counts only changes that passed every check.
    /// Lock order: the state write lock is held while the limits' lock is taken, never the other
    /// way round.
    ///
    /// Returns the version this change made: the journal's sequence number, the number the
    /// line format carries (`docs/STATE-PROTOCOL.md`). The answer to the visitor's own action
    /// reports it as `"v"`, so that the page can apply the change to its copy itself.
    ///
    /// From `final_at` on (and once the final state is published, `finished`, whatever the clock
    /// says later), a change of the public state is refused here, under the lock, with the code
    /// its own rule gives after the close. The rules read the clock before they take the lock,
    /// so without this a registration checked a moment before `final_at` could land a moment
    /// after the FINAL went out, and the pages that stopped asking would never see it. A new
    /// account changes nothing public and is still accepted.
    fn commit(&self, state: &mut State, event: &Event) -> Result<u64, Rejection> {
        let is_final = self.is_final() || date::now() >= self.final_at;
        if is_final {
            match event {
                Event::Registered(_) => return Err(Rejection(409, "closed")),
                Event::Cancelled { .. } => return Err(Rejection(409, "cancel_closed")),
                Event::Edited { .. } => return Err(Rejection(409, "edit_closed")),
                Event::AccountCreated(_) => {}
            }
        }
        if !limit::allow_change() {
            return Err(Rejection(429, "rate_limited"));
        }
        let version = self.log(event).map_err(|_| Rejection(500, "storage"))?;
        state.apply(event);
        // Final stays final: a clock that steps back after the FINAL went out does not undo it.
        let set = prepare(state, version, is_final);
        if set.is_final {
            self.finished.store(true, Ordering::SeqCst);
        }
        self.published.publish(set);
        self.compact_if_needed(state);
        Ok(version)
    }

    /// Rewrites the journal once it holds `COMPACT_AFTER` records more than the live content.
    /// Called by `commit` with the state write lock held, after the change is in memory, so
    /// `to_events` already contains it. An error is printed by `rewrite` and not returned: the
    /// change is safely in the old journal and the client is told it succeeded.
    fn compact_if_needed(&self, state: &State) {
        let mut journal = self.journal.lock().unwrap(); // `rewrite` never panics: never poisoned
        if journal.records() >= state.live() + COMPACT_AFTER {
            let _ = journal.rewrite(&state.to_events(), state.next);
        }
    }

    /// A new registration. Returns it together with the secret token, which the server does not
    /// keep, and the version the change made (`commit`).
    pub fn register(&self, new: NewRegistration) -> Result<(Registration, String, u64), Rejection> {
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
            // Without an account a registration always takes a regular place.
            vip: false,
        };
        let (reg, version) = self.add(reg)?;
        Ok((reg, token, version))
    }

    /// The person behind a JMBG, if the typed name is theirs: (first name, last name) as the
    /// citizens database spells them. Case and extra spaces in the typed name do not matter.
    ///
    /// Both ways to fail, a JMBG nobody in the database has and a name that is not the JMBG's,
    /// give the same `403 not_verified`. Two codes would tell anyone who tries a JMBG with any
    /// name whether that JMBG belongs to a real person; one code says only "these three do not
    /// go together", which is all an honest visitor needs to fix a typing mistake.
    fn check_citizen(&self, jmbg: &str, typed: &str) -> Result<(String, String), Rejection> {
        const NOT_VERIFIED: Rejection = Rejection(403, "not_verified");
        let Some((first, last)) = self.citizens.lookup(jmbg) else {
            return Err(NOT_VERIFIED);
        };
        let typed = typed.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
        if typed != format!("{} {}", first, last).to_lowercase() {
            return Err(NOT_VERIFIED);
        }
        Ok((first, last))
    }

    /// The part of registering that needs the state: a free place, the one-race-per-day rule and
    /// a start number. One write lock covers both the checks and the write, so two clients can
    /// never take the same last place. `reg` is complete except for its number.
    ///
    /// The free place is looked for in the registration's own pool: a VIP registration needs one
    /// of the race's `VIP_PLACES`, a regular one one of its `capacity()` regular places.
    /// Returns the registration with its number and the version the change made.
    fn add(&self, mut reg: Registration) -> Result<(Registration, u64), Rejection> {
        let mut state = self.state.write().unwrap();
        if state.taken(reg.race, reg.vip) >= reg.race.places(reg.vip) {
            return Err(Rejection(409, "full"));
        }
        if state.regs.iter().any(|r| r.jmbg == reg.jmbg && r.race.day() == reg.race.day()) {
            return Err(Rejection(409, "day_taken"));
        }
        reg.num = state.next_number(reg.race);
        let version = self.commit(&mut state, &Event::Registered(reg.clone()))?;
        Ok((reg, version))
    }

    /// Cancelling needs the right token and is allowed until 48 hours before the start.
    /// Returns the version the change made.
    pub fn cancel(&self, num: u16, token: &str) -> Result<u64, Rejection> {
        let hash = crypto::sha256_hex(token.as_bytes());
        let mut state = self.state.write().unwrap();
        let reg = match state.regs.iter().find(|r| r.num == num) {
            Some(r) if crypto::same(&r.token_hash, &hash) => r,
            _ => return Err(Rejection(403, "bad_code")),
        };
        if !reg.race.is_open(date::now()) {
            return Err(Rejection(409, "cancel_closed"));
        }
        self.commit(&mut state, &Event::Cancelled { num, at: date::now() })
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
    /// carries the new session's token and the version the change made. The checks come in the
    /// order the API documents them.
    pub fn create_account(
        &self,
        username: &str,
        password: &str,
        name: &str,
        jmbg: &str,
        email: &str,
    ) -> Result<(Account, String, u64), Rejection> {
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
        let version = self.commit(&mut state, &Event::AccountCreated(account.clone()))?;
        drop(state);
        // The account is stored. If no session can be made (no random bytes), the user can
        // still log in a moment later.
        let Ok(token) = self.sessions.create(account.id, date::now()) else {
            return Err(Rejection(500, "storage"));
        };
        Ok((account, token, version))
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

    /// Registration for a logged-in user: only race, shirt and package (`vip`) are chosen; the
    /// JMBG, the name and the e-mail come from the account. There is no cancellation token
    /// (`token_hash` is `-`, which no token hashes to): the account itself is the proof of
    /// ownership. Returns the registration and the version the change made.
    pub fn register_for_account(
        &self,
        account: &Account,
        race: Race,
        shirt: Shirt,
        vip: bool,
    ) -> Result<(Registration, u64), Rejection> {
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
            vip,
        })
    }

    /// Every registration the account owns (`Account::owns`), including ones made before the
    /// account existed under the same JMBG and e-mail.
    pub fn owned_by(&self, account: &Account) -> Vec<Registration> {
        let state = self.state.read().unwrap();
        state.regs.iter().filter(|r| account.owns(r)).cloned().collect()
    }

    /// One registration of the account, by start number. `None` both when the number does not
    /// exist and when somebody else owns it: the caller answers `404` in both cases, so nobody
    /// can find out which numbers belong to other people.
    pub fn owned_one(&self, account: &Account, num: u16) -> Option<Registration> {
        let state = self.state.read().unwrap();
        state.owned(account, num).cloned()
    }

    /// A logged-in user changes the race and the shirt of one of their registrations.
    ///
    /// A change of race obeys every rule a new registration obeys: the target race must still be
    /// open, have a free place in the registration's own pool (a VIP registration needs a VIP
    /// place) and lie on a day on which this person has no other registration. The registration
    /// being edited does not block itself, so moving between the two Saturday races is allowed.
    ///
    /// The checks and the write happen under one write lock, exactly as in `add`. If any check
    /// fails, nothing is written and the registration keeps its old place: the old place is only
    /// given up by the same journal record that takes the new one.
    ///
    /// The start number changes only with the race (the new one comes from the target race's
    /// block). The package, the payment reference and the registration date never change.
    ///
    /// Returns the registration as it is now and the version the change made, or `None` when
    /// nothing changed and nothing was written: then there is no own change for the page to apply.
    pub fn edit(
        &self,
        account: &Account,
        num: u16,
        race: Race,
        shirt: Shirt,
    ) -> Result<(Registration, Option<u64>), Rejection> {
        let now = date::now();
        let mut state = self.state.write().unwrap();
        let Some(reg) = state.owned(account, num) else {
            return Err(Rejection(404, "no_registration"));
        };
        // The registration as it is now; `reg` borrows the state, which `commit` needs below.
        let (old_race, old_shirt, vip, jmbg) = (reg.race, reg.shirt, reg.vip, reg.jmbg.clone());
        if !old_race.is_open(now) {
            return Err(Rejection(409, "edit_closed"));
        }
        if race == old_race && shirt == old_shirt {
            // Nothing to change: nothing is written, and the public state stays as it is.
            return Ok((reg.clone(), None));
        }
        let new_num = if race == old_race {
            num // only the shirt changes: same place, same number
        } else {
            if !race.is_open(now) {
                return Err(Rejection(409, "closed"));
            }
            if state.taken(race, vip) >= race.places(vip) {
                return Err(Rejection(409, "full"));
            }
            // The same rule as in `add`, except that the edited registration itself does not
            // count: it leaves its old race in the same step.
            if state.regs.iter().any(|r| r.num != num && r.jmbg == jmbg && r.race.day() == race.day()) {
                return Err(Rejection(409, "day_taken"));
            }
            state.next_number(race)
        };
        let event = Event::Edited { old: num, new: new_num, race, shirt };
        let version = self.commit(&mut state, &event)?;
        // `apply` has just put it there under the new number.
        match state.regs.iter().find(|r| r.num == new_num) {
            Some(edited) => Ok((edited.clone(), Some(version))),
            None => Err(Rejection(500, "storage")), // cannot happen, see `State::apply`
        }
    }

    /// A logged-in user cancels one of their registrations, until 48 hours before the start.
    /// The place is free for the next registration as soon as this returns. Another account's
    /// registration answers exactly like a number that does not exist. Returns the version the
    /// change made.
    pub fn cancel_for_account(&self, account: &Account, num: u16) -> Result<u64, Rejection> {
        let now = date::now();
        let mut state = self.state.write().unwrap();
        let Some(reg) = state.owned(account, num) else {
            return Err(Rejection(404, "no_registration"));
        };
        if !reg.race.is_open(now) {
            return Err(Rejection(409, "cancel_closed"));
        }
        self.commit(&mut state, &Event::Cancelled { num, at: now })
    }
}

impl State {
    /// The live content as journal events: every account, then every registration in list
    /// order. This is the definition of "live": replaying these events on top of the header's
    /// next start numbers (`state.next`) must rebuild exactly this state. A topic that adds an
    /// event type or a field to the state keeps that rule here. Cancellations and edits are
    /// already folded into the registrations they changed.
    fn to_events(&self) -> Vec<Event> {
        let accounts = self.accounts.iter().map(|a| Event::AccountCreated(a.clone()));
        accounts.chain(self.regs.iter().map(|r| Event::Registered(r.clone()))).collect()
    }

    /// How many records `to_events` gives.
    fn live(&self) -> usize {
        self.accounts.len() + self.regs.len()
    }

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

    /// The places of one pool of a race that are taken: the VIP ones when `vip`, the regular
    /// ones otherwise. The two pools never borrow from each other.
    fn taken(&self, race: Race, vip: bool) -> usize {
        self.regs.iter().filter(|r| r.race == race && r.vip == vip).count()
    }

    /// The registration with this start number, if the account owns it (`Account::owns`).
    fn owned(&self, account: &Account, num: u16) -> Option<&Registration> {
        self.regs.iter().find(|r| r.num == num && account.owns(r))
    }

    /// The first number from the counter on, inside the race's block, that no live
    /// registration holds. It always ends: a race has fewer than 99 places, regular and VIP
    /// together, so at most 98 numbers of the block can be in use.
    fn next_number(&self, race: Race) -> u16 {
        let mut num = self.next[race.idx()];
        while self.regs.iter().any(|r| r.num == num) {
            num = after(race, num);
        }
        num
    }

    /// The only function that changes the state, for the replay at start and for live requests
    /// alike: the state after a restart is therefore exactly the state before it.
    ///
    /// It also keeps the public records of the change in `recent` (docs/STATE-PROTOCOL.md): a
    /// registration is a put, a cancellation a remove, an edit to another start number a remove
    /// and a put (the entry goes to the end of the list, see `apply_edit`).
    fn apply(&mut self, event: &Event) {
        let mut lines = Vec::new();
        match event {
            Event::Registered(reg) => {
                wire::put(&mut lines, reg.num, wire::code(reg.race, reg.vip), &reg.full_name());
                self.apply_add(reg.clone());
            }
            Event::Cancelled { num, .. } => {
                wire::remove(&mut lines, *num);
                self.regs.retain(|r| r.num != *num);
            }
            // Nothing public changes; the account only becomes known to `login`.
            Event::AccountCreated(account) => self.accounts.push(account.clone()),
            Event::Edited { old, new, race, shirt } => {
                self.apply_edit(*old, *new, *race, *shirt);
                // A shirt-only edit keeps the number and changes nothing public.
                if new != old {
                    if let Some(reg) = self.regs.iter().find(|r| r.num == *new) {
                        wire::remove(&mut lines, *old);
                        wire::put(&mut lines, reg.num, wire::code(reg.race, reg.vip), &reg.full_name());
                    }
                }
            }
        }
        self.recent.push_back(lines);
        if self.recent.len() > LOG {
            self.recent.pop_front();
        }
    }

    /// The registration that had number `old` now has number `new`, race `race` and shirt
    /// `shirt`; the place in its old race is free from this moment. When the number changed, the
    /// new race's counter moves on as in `apply_add`, so a replay leaves it where it was. A record
    /// whose registration does not exist changes nothing (`edit` never writes one).
    ///
    /// A registration whose number changed also moves to the end of the list. A client learns of
    /// the edit as "remove the old number, put the new one" (`GET /s/<N>`), and a put of a number
    /// it does not have goes to the end of its copy; the server's list does the same, so both
    /// stay in the same order without a record type of its own for edits.
    fn apply_edit(&mut self, old: u16, new: u16, race: Race, shirt: Shirt) {
        let Some(at) = self.regs.iter().position(|r| r.num == old) else {
            return;
        };
        let mut reg = self.regs.remove(at);
        reg.num = new;
        reg.race = race;
        reg.shirt = shirt;
        if new == old {
            self.regs.insert(at, reg);
        } else {
            self.next[race.idx()] = after(race, new);
            self.regs.push(reg);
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
    ///
    /// VIP places cost as few bytes as possible, because every visitor downloads this: one
    /// `"vip":5` for all races (the number of VIP places per race), and a fourth element `1` only
    /// in the list entries of VIP registrations (`[104,"Ana Petrović",0,1]`). A regular entry is
    /// unchanged. `taken` counts regular places only, so it still compares with `capacity`; the
    /// page counts a race's taken VIP places in the list.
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
                    self.taken(*r, false)
                )
            })
            .collect();
        let list: Vec<String> = self
            .regs
            .iter()
            .map(|r| {
                let vip = if r.vip { ",1" } else { "" };
                format!(r#"[{},"{}",{}{}]"#, r.num, json_escape(&r.full_name()), r.race.idx(), vip)
            })
            .collect();
        let mut json =
            format!(r#"{{"races":[{}],"vip":{},"list":[{}]"#, races.join(","), VIP_PLACES, list.join(","));
        // Only when the clock is shifted for testing (FAKE_NOW): the page adds it to its own clock.
        if date::shift() != 0 {
            json.push_str(&format!(r#","skew":{}"#, date::shift()));
        }
        json.push('}');
        let etag = format!("\"{}\"", &crypto::sha256_hex(json.as_bytes())[..16]);
        (json, etag)
    }

    /// The public state in the line format: header (RESET, FINAL when `is_final`, `version`),
    /// config, then one line per registration in the order of the list, as in `public_json`. No
    /// JMBG, no e-mail: only the start number, a code for race and VIP, and the name.
    fn public_lines(&self, version: u64, is_final: bool) -> Vec<u8> {
        let mut out = Vec::new();
        wire::header(&mut out, wire::RESET | if is_final { wire::FINAL } else { 0 }, version);
        wire::config(&mut out, date::shift());
        for r in &self.regs {
            wire::put(&mut out, r.num, wire::code(r.race, r.vip), &r.full_name());
        }
        out
    }
}

/// `d2-web-server salvage`, a command a person types once when the server refuses to start on a
/// journal that is damaged in the middle (exit status 3). It keeps every record whose checksum is
/// correct, writes a clean journal in place of the damaged one and keeps the damaged one under a
/// second name (`Journal::replace_with`). What it lost is reported by line number and byte
/// offset only: the report never holds a name, a JMBG, an e-mail address or a password hash.
///
/// A journal that is intact, or has only an unfinished last record (which the server cuts off
/// by itself), is not touched. A foreign one gets the server's own refusal, kind InvalidData
/// (exit status 3): salvage is for damage, not for files of another version. Any other error,
/// such as a server holding the folder, is returned as it is (exit status 1) with nothing changed.
///
/// The state is rebuilt by `State::apply`, as at start, with relaxed rules: a registration, or
/// an edit to another number, whose start number a kept registration already holds is dropped
/// (a lost cancellation had freed that number); a cancellation or an edit of a number that is
/// not there changes nothing (that is `apply`'s own rule).
pub fn salvage(dir: &str) -> io::Result<()> {
    let (mut journal, bytes, found) = Journal::open_for_salvage(Path::new(dir))?;
    let path = Path::new(dir).join(journal::FILE_NAME);
    if !matches!(found.verdict, Verdict::Damaged { .. }) {
        if let Some(e) = journal::refusal(&path, &found.verdict) {
            return Err(e);
        }
        println!("journal: nothing to salvage, the server can start");
        return Ok(());
    }
    let (header, records, lost) = journal::scan_lenient(&bytes);

    // Next start numbers, per race: the highest of the header's value (if line 1 is kept), the
    // race's first number, and one more than any number a kept record gave out in that race,
    // cancelled ones included, so that a number a lost registration may hold is not handed out
    // soon again. Past the end of the block it wraps, as `after` does.
    let mut next = header.as_ref().map_or(Race::ALL.map(Race::first_number), |h| h.next);
    let mut version = header.as_ref().map_or(0, |h| h.base_seq);
    let mut state = State { regs: Vec::new(), next, accounts: Vec::new(), recent: VecDeque::new() };
    let mut dropped = 0;
    for record in &records {
        version = version.max(record.seq);
        let given = match &record.event {
            Event::Registered(reg) => Some((reg.race, reg.num, true)),
            Event::Edited { old, new, race, .. } => Some((*race, *new, new != old)),
            _ => None,
        };
        if let Some((race, num, new_number)) = given {
            let i = race.idx();
            next[i] = next[i].max(num + 1);
            if new_number && state.regs.iter().any(|r| r.num == num) {
                dropped += 1;
                continue;
            }
        }
        state.apply(&record.event);
    }
    for race in Race::ALL {
        let i = race.idx();
        if next[i] > race.last_number() {
            next[i] = race.first_number();
        }
    }
    state.next = next;

    // A new id: the content of a version may now differ from what clients were told.
    let header = Header { id: crypto::random_hex(8)?, base_seq: version, next };
    let damaged = journal.replace_with(&header, &state.to_events())?;

    // One print call for the whole report: every call site of `println!` costs code.
    let mut lines = String::new();
    for l in &lost {
        lines.push_str(&format!("\n             line {}, offset {}, {} bytes", l.line, l.offset, l.len));
    }
    let count = Race::ALL.map(|r| state.taken(r, false) + state.taken(r, true));
    print!(
        "journal: salvage of {}\n  kept     {} records\n  lost     {} lines:{}\n  dropped  {} duplicate registrations\n  \
         result   {} + {} + {} registrations (21 km, 10 km, 42 km), {} accounts, version {}, next start numbers {}, {}, {}\n  \
         the damaged original is kept as {}\n\
         A lost line was a registration, a cancellation, an edit or an account; the program cannot tell which.\n\
         Compare the result with {} before starting the server.\n\
         Pages left open in a browser must be reloaded after the server starts.\n",
        path.display(),
        records.len(),
        lost.len(),
        lines,
        dropped,
        count[0],
        count[1],
        count[2],
        state.accounts.len(),
        version,
        next[0],
        next[1],
        next[2],
        damaged.display(),
        damaged.display()
    );
    Ok(())
}

/// Every prepared response that belongs to this state. Called once at start, after every
/// change that reached the journal and once at the moment the state becomes final
/// (`App::close_if_due`). `version` is the journal's sequence number after that change
/// (`Journal::seq`), the one version number of the state; the set carries it. Another topic that
/// wants a response built once per state adds its one line here.
///
/// `is_final`: the clock has passed `model::final_at` (every race closed for registering,
/// editing and cancelling; the caller compares). Then every `/s` answer carries the FINAL flag
/// and `/s`, `/s/<N>` and the page may be cached for a day (docs/STATE-PROTOCOL.md, "The final
/// state").
fn prepare(state: &State, version: u64, is_final: bool) -> Set {
    let mut set = Set::new();
    set.version = version;
    set.is_final = is_final;
    let flags = if is_final { wire::FINAL } else { 0 };

    let (json, etag) = state.public_json();
    let ok = Wire::build(
        200,
        &[("Content-Type", "application/json"), ("ETag", &etag), ("Cache-Control", "no-cache")],
        json.as_bytes(),
    );
    let not_modified = Wire::build(304, &[("ETag", &etag)], b"");
    set.add("/api/state", Entry::new(ok).with_validator(&etag, not_modified));

    // `GET /s`: the same public state in the line format (docs/STATE-PROTOCOL.md), always as a
    // full state (RESET). No Content-Type: the page reads it as text, and the body starts with
    // `1`, so no browser sniffs it as HTML. No ETag: the version is in the URL of the questions.
    let cache = [("Cache-Control", if is_final { wire::CACHE_FINAL } else { wire::CACHE_CONTROL })];
    let full = state.public_lines(version, is_final);
    set.add("/s", Entry::new(Wire::build(200, &cache, &full)));
    // `GET /`: the page with this same full state inside it (#71, docs/PAGE.md), so a first
    // visit needs no second request.
    assets::add_prepared(&mut set, &full, is_final);

    // `GET /s/<N>`, "what changed since version N?". One prepared answer per N that has a short
    // one: N = version is "nothing new", a 204 with no body; N = version - d is the changes of
    // the last d records, as long as they are shorter than the full state. Every other N (older,
    // from the future, with leading zeros) is not here and gets the full state
    // (`router::state_since`).
    //
    // Once final, "nothing new" is no longer empty: it is the header with FINAL alone (`12<V>`,
    // a 200 of a few bytes), so that a page learns FINAL from the server's clock, not its own.
    if is_final {
        let mut header = Vec::new();
        wire::header(&mut header, wire::FINAL, version);
        set.add(&format!("/s/{}", version), Entry::new(Wire::build(200, &cache, &header)));
    } else {
        set.add(&format!("/s/{}", version), Entry::new(Wire::build(204, &cache, b"")));
    }
    for (i, body) in wire::changes(version, flags, &state.recent, full.len()).iter().enumerate() {
        // `changes` gives at most one body per record in `recent`, and every record has its own
        // version from 1 up to `version`, so this never goes below 0; `checked_sub` makes sure.
        let Some(since) = version.checked_sub(1 + i as u64) else { break };
        set.add(&format!("/s/{}", since), Entry::new(Wire::build(200, &cache, body)));
    }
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

    /// Opens a data folder in a test. Another test may be starting a child process at this very
    /// moment (the abort test below runs one): between its fork and its exec the child holds a
    /// copy of every file this process has open, the lock on a folder we have just closed among
    /// them, so for an instant that folder still looks taken and `App::open` refuses. The server
    /// itself never starts a process, so only tests have to wait this out.
    ///
    /// The tests change the state through `commit` whatever today's date is, so the app they get
    /// never becomes final (`final_at` far in the future); the final state has its own test.
    fn open(path: &str) -> App {
        for _ in 0..400 {
            match App::open(path) {
                Ok(mut app) => {
                    app.final_at = i64::MAX;
                    app.finished = AtomicBool::new(false);
                    return app;
                }
                Err(e) if e.to_string().contains("already using") => {
                    std::thread::sleep(std::time::Duration::from_millis(5))
                }
                Err(e) => panic!("cannot open {}: {}", path, e),
            }
        }
        panic!("{} stayed locked for two seconds", path);
    }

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
            vip: false,
        }
    }

    fn empty_state() -> State {
        State { regs: Vec::new(), next: Race::ALL.map(Race::first_number), accounts: Vec::new(), recent: VecDeque::new() }
    }

    /// Regular and VIP places of a race are two counters that never mix, and the public state
    /// marks only VIP entries, with a fourth element.
    #[test]
    fn pools_are_counted_separately() {
        let mut state = empty_state();
        for num in 101..=130 {
            state.apply_add(reg(num, Race::Half)); // all 30 regular places of the half marathon
        }
        state.apply_add(Registration { vip: true, ..reg(131, Race::Half) });
        state.apply_add(Registration { vip: true, ..reg(201, Race::Ten) });
        assert_eq!(state.taken(Race::Half, false), Race::Half.capacity());
        assert_eq!(state.taken(Race::Half, true), 1, "the full regular pool leaves the VIP pool alone");
        assert_eq!((state.taken(Race::Ten, false), state.taken(Race::Ten, true)), (0, 1));
        let json = state.public_json().0;
        assert!(json.contains(r#""capacity":30,"taken":30}"#), "taken counts regular places only");
        assert!(json.contains(r#"],"vip":5,"list":["#));
        assert!(json.contains(r#"[130," ",0],[131," ",0,1],[201," ",1,1]"#), "{}", json);
    }

    /// An edit moves the registration and frees its old place; a shirt-only edit keeps the number
    /// and leaves the counter alone; an edit of a number that does not exist changes nothing.
    #[test]
    fn edit_moves_the_registration() {
        let mut state = empty_state();
        state.apply_add(reg(101, Race::Half));
        state.apply(&Event::Edited { old: 101, new: 101, race: Race::Half, shirt: Shirt::XL });
        assert_eq!((state.regs[0].num, state.regs[0].shirt), (101, Shirt::XL));
        assert_eq!(state.next, [102, 201, 301]);
        state.apply(&Event::Edited { old: 101, new: 201, race: Race::Ten, shirt: Shirt::XL });
        assert_eq!((state.regs[0].num, state.regs[0].race), (201, Race::Ten));
        assert_eq!((state.taken(Race::Half, false), state.taken(Race::Ten, false)), (0, 1));
        assert_eq!(state.next, [102, 202, 301], "the target race's counter moved on");
        state.apply(&Event::Edited { old: 150, new: 301, race: Race::Full, shirt: Shirt::S });
        assert_eq!(state.regs.len(), 1);
        assert_eq!(state.regs[0].num, 201);
    }

    /// The body of the prepared answer to `target`, if there is one, and its status.
    fn answer(set: &Set, target: &str) -> Option<(u16, Vec<u8>)> {
        let wire = set.find(target.as_bytes())?.pick(None, None);
        let status = std::str::from_utf8(&wire.bytes()[9..12]).unwrap().parse().unwrap(); // "HTTP/1.1 204"
        Some((status, wire.bytes()[wire.head_len()..].to_vec()))
    }

    /// The page of every version carries exactly the full state of `GET /s` of that version
    /// (#71), and nothing else differs from the page with an empty slot.
    #[test]
    fn page_carries_the_full_state() {
        let mut state = empty_state();
        for (version, num) in [(0, None), (1, Some(101)), (2, Some(102))] {
            if let Some(num) = num {
                state.apply(&Event::Registered(reg(num, Race::Half)));
            }
            let set = prepare(&state, version, false);
            let (_, full) = answer(&set, "/s").unwrap();
            let (status, page) = answer(&set, "/").unwrap();
            let slot = b"<script id=\"s0\" type=\"text/plain\">";
            let at = page.windows(slot.len()).position(|w| w == slot).unwrap() + slot.len();
            let mut empty = page[..at].to_vec();
            empty.extend_from_slice(&page[at + full.len()..]);
            assert_eq!((status, &page[at..at + full.len()]), (200, &full[..]));
            assert_eq!(empty, assets::INDEX);
        }
    }

    /// Every prepared "changes since N" is shorter than the full state, there are at most `LOG`
    /// of them, `/s/<V>` is the empty 204, and an older N or one from the future has no entry
    /// (the router then answers the full state).
    #[test]
    fn changes_never_exceed_the_full_state() {
        let mut state = empty_state();
        let mut version = 0;
        // 30 registrations, then 30 cancellations of the same numbers, then an edit: at every
        // step the changes grow while the full state first grows and then shrinks to nothing.
        let mut events: Vec<Event> = (101..=130).map(|n| Event::Registered(reg(n, Race::Half))).collect();
        events.extend((101..=130).map(|num| Event::Cancelled { num, at: 1_800_000_000 }));
        events.push(Event::Registered(reg(131, Race::Half)));
        events.push(Event::Edited { old: 131, new: 201, race: Race::Ten, shirt: Shirt::M });
        for event in &events {
            state.apply(event);
            version += 1;
            let set = prepare(&state, version, false);
            let (_, full) = answer(&set, "/s").unwrap();
            assert_eq!(answer(&set, &format!("/s/{}", version)), Some((204, Vec::new())));
            assert_eq!(answer(&set, &format!("/s/{}", version + 1)), None);
            let (mut answered, mut gap) = (0, false);
            for d in 1..=version {
                if let Some((status, body)) = answer(&set, &format!("/s/{}", version - d)) {
                    // The answerable versions are the newest ones, with no gap.
                    assert!(!gap, "version {}: an answer for {} after a gap", version, version - d);
                    assert_eq!(status, 200);
                    assert!(body.len() < full.len(), "version {} since {}: {} >= {}", version, version - d, body.len(), full.len());
                    assert!(body.starts_with(format!("10{}\n", version).as_bytes()));
                    answered += 1;
                } else {
                    gap = true;
                }
            }
            assert!(answered <= LOG, "{} answers", answered);
        }
        // The last change is the edit: a remove and a put, and the entry is at the end of the list.
        let set = prepare(&state, version, false);
        let expected = format!("10{}\n-131\n2011 \n", version);
        assert_eq!(answer(&set, &format!("/s/{}", version - 1)), Some((200, expected.into_bytes())));
        assert_eq!(state.regs.last().map(|r| r.num), Some(201));
    }

    /// The memory the answers to `/s/<N>` take at full state, counted, not measured: every place
    /// taken (90) by a name of 22 bytes, the longest in data/citizens.csv, so the last 32 changes
    /// are the longest records there can be and every one of the 32 lists is published.
    #[test]
    fn changes_memory_at_full_state() {
        let mut state = empty_state();
        let mut version = 0;
        for race in Race::ALL {
            for num in race.first_number()..race.first_number() + race.capacity() as u16 {
                let reg = Registration { first: "Aleksandra".into(), last: "Mladenović".into(), ..reg(num, race) };
                state.apply(&Event::Registered(reg));
                version += 1;
            }
        }
        let set = prepare(&state, version, false);
        // Each published target costs its response bytes, the target, one slot of the sorted list
        // and the two counters in front of the bytes of an `Arc`.
        let slot = std::mem::size_of::<(Vec<u8>, Entry)>() + 2 * std::mem::size_of::<usize>();
        let (mut responses, mut entries) = (0, 0);
        for n in 0..=version {
            let target = format!("/s/{}", n);
            if let Some(entry) = set.find(target.as_bytes()) {
                responses += entry.pick(None, None).bytes().len();
                entries += target.len() + slot;
            }
        }
        let recent: usize =
            state.recent.iter().map(|r| r.len()).sum::<usize>() + LOG * std::mem::size_of::<Vec<u8>>();
        println!(
            "since-entries count={} responses={} B overhead={} B recent={} B total={} B",
            LOG + 1,
            responses,
            entries,
            recent,
            responses + entries + recent
        );
        assert!(answer(&set, &format!("/s/{}", version - LOG as u64)).is_some(), "all 32 lists are published");
        assert!(responses + entries + recent < 24 * 1024);
    }

    /// The head of the prepared answer to `target`, up to the empty line.
    fn head(set: &Set, target: &str) -> String {
        let wire = set.find(target.as_bytes()).unwrap().pick(None, None);
        String::from_utf8_lossy(&wire.bytes()[..wire.head_len()]).into_owned()
    }

    /// Before the final moment `/s` is a RESET for 5 s and "nothing new" the empty 204; from it on
    /// every `/s` answer carries FINAL and a day of caching, `/s/<V>` is the 5-byte header alone,
    /// and the page is cached for a day too.
    #[test]
    fn prepare_marks_the_final_state() {
        let mut state = empty_state();
        for event in [Event::Registered(reg(101, Race::Half)), Event::Registered(reg(301, Race::Full))] {
            state.apply(&event);
        }
        let open = prepare(&state, 90, false);
        assert!(!open.is_final);
        assert!(answer(&open, "/s").unwrap().1.starts_with(b"1190\n"));
        assert_eq!(answer(&open, "/s/90"), Some((204, Vec::new())));
        assert_eq!(answer(&open, "/s/89"), Some((200, b"1090\n3012 \n".to_vec())));
        for target in ["/s", "/s/90", "/s/89"] {
            assert!(head(&open, target).contains("\r\nCache-Control:max-age=5\r\n"), "{}", target);
        }
        assert!(head(&open, "/").contains("\r\nCache-Control:max-age=0, s-maxage=1\r\n"));

        let fin = prepare(&state, 90, true);
        assert!(fin.is_final);
        let (status, full) = answer(&fin, "/s").unwrap();
        assert_eq!(status, 200);
        assert_eq!(&full[..5], b"1390\n", "RESET and FINAL");
        assert_eq!(&full[5..], &answer(&open, "/s").unwrap().1[5..], "the same state");
        assert_eq!(answer(&fin, "/s/90"), Some((200, b"1290\n".to_vec())));
        assert_eq!(answer(&fin, "/s/89"), Some((200, b"1290\n3012 \n".to_vec())));
        for target in ["/s", "/s/90", "/s/89", "/"] {
            assert!(head(&fin, target).contains("\r\nCache-Control:max-age=86400\r\n"), "{}", target);
        }
        // The page carries the final state, so a page loaded from then on never asks at all.
        let (_, page) = answer(&fin, "/").unwrap();
        assert!(page.windows(full.len()).any(|w| w == &full[..]));
        // The bytes of "nothing new" once final: 87 B, the head 82 and the body 5.
        let nothing = fin.find(b"/s/90").unwrap().pick(None, None);
        assert_eq!((nothing.head_len(), nothing.bytes().len()), (82, 87));
    }

    /// `final_at` is exactly when every rule that changes a registration has closed: one second
    /// before it the marathon still takes registrations, edits and cancellations (they all ask
    /// `is_open`), at it no race does.
    #[test]
    fn final_at_is_when_the_last_rule_closes() {
        let at = model::final_at();
        assert_eq!(at, Race::Full.closes());
        assert!(Race::ALL.iter().all(|r| !r.is_open(at)));
        assert!(Race::ALL.iter().any(|r| r.is_open(at - 1)));
        assert!(Race::Full.is_open(at - 60) && !Race::Half.is_open(at - 60) && !Race::Ten.is_open(at - 60));
    }

    /// The timer's republishing (`close_if_due`), on a running app whose final moment is put an
    /// hour from now: before the moment nothing happens, at it the same version is published once
    /// more with FINAL, any later call does nothing, and from then on every public change is
    /// refused with its own code while a new account is still accepted and the state stays final.
    #[test]
    fn the_final_moment_is_published_once() {
        let dir = std::env::temp_dir().join(format!("d2-store-{}-final", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        crypto::init().unwrap(); // a new journal's id is random; every Linux has /dev/urandom
        let mut app = open(dir.to_str().unwrap()); // temp_dir is valid UTF-8 here
        let at = date::now() + 3600;
        app.final_at = at;
        let current = |app: &App| {
            let mut reader = crate::prepared::Reader::new(&app.published);
            let set = reader.current(&app.published);
            (set.version, set.is_final, answer(set, "/s").unwrap().1[..2].to_vec())
        };
        {
            let mut state = app.state.write().unwrap();
            app.commit(&mut state, &Event::Registered(reg(301, Race::Full))).unwrap();
        }
        assert_eq!(current(&app), (1, false, b"11".to_vec()));
        assert!(!app.close_if_due(at - 60) && !app.close_if_due(at - 1));
        assert_eq!(current(&app), (1, false, b"11".to_vec()), "one minute and one second before: not final");
        assert!(app.close_if_due(at), "the first call at the moment publishes");
        assert_eq!(current(&app), (1, true, b"13".to_vec()), "the same version, now final");
        assert!(!app.close_if_due(at) && !app.close_if_due(at + 60), "and only the first");

        let mut state = app.state.write().unwrap();
        for (event, code) in [
            (Event::Registered(reg(302, Race::Full)), "closed"),
            (Event::Cancelled { num: 301, at: 0 }, "cancel_closed"),
            (Event::Edited { old: 301, new: 301, race: Race::Full, shirt: Shirt::XL }, "edit_closed"),
        ] {
            assert_eq!(app.commit(&mut state, &event).err().map(|r| (r.0, r.1)), Some((409, code)));
        }
        assert_eq!(app.commit(&mut state, &Event::AccountCreated(account(1, "ana_90", "correct horse 1"))).ok(), Some(2));
        drop(state);
        // The clock of this test is an hour before `at`: a final state stays final all the same.
        assert_eq!(current(&app), (2, true, b"13".to_vec()));
        drop(app);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn start_numbers_wrap_and_skip_live_ones() {
        let mut state = empty_state();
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

    /// The version of the set every loop would serve right now.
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
            let app = open(path);
            assert_eq!(published_version(&app), 0);
            let mut state = app.state.write().unwrap();
            for (n, event) in [
                Event::Registered(named(101, Race::Half, "Ana")),
                Event::Registered(named(102, Race::Half, "Bojan")),
                Event::Registered(named(201, Race::Ten, "Vesna")),
                Event::Cancelled { num: 102, at: 1_800_000_000 },
                Event::Registered(Registration { vip: true, ..named(103, Race::Half, "Goran") }),
                Event::Edited { old: 103, new: 202, race: Race::Ten, shirt: Shirt::XL },
            ]
            .iter()
            .enumerate()
            {
                // The version an own action reports as "v" (#41): this change's sequence number.
                assert_eq!(app.commit(&mut state, event).unwrap(), n as u64 + 1, "commit returns the new version");
            }
            let version = app.journal.lock().unwrap().seq();
            assert_eq!(version, 6, "one version per accepted change");
            let snapshot = (version, state.public_json().0, state.next);
            drop(state);
            assert_eq!(published_version(&app), version, "the published set carries the new version");
            snapshot
            // `app` is dropped here: the journal closes and the folder is free for the next open.
        };

        let app = open(path);
        assert_eq!(app.journal.lock().unwrap().seq(), version);
        assert_eq!(published_version(&app), version);
        let state = app.state.read().unwrap();
        assert_eq!(state.public_json().0, json, "same list after the restart");
        assert!(json.contains("Ana") && json.contains("Vesna") && !json.contains("Bojan"));
        assert!(json.contains(r#"[202,"Goran ",1,1]"#), "the VIP edit is replayed: {}", json);
        assert_eq!(state.next, next, "start numbers continue where they stopped");
        drop(state);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn to_events_rebuilds_the_state() {
        let mut state = empty_state();
        for event in [
            Event::Registered(reg(101, Race::Half)),
            Event::Registered(reg(102, Race::Half)),
            Event::Registered(Registration { vip: true, ..reg(201, Race::Ten) }),
            Event::Cancelled { num: 102, at: 1_800_000_000 },
        ] {
            state.apply(&event);
        }
        let mut again = empty_state();
        for event in state.to_events() {
            again.apply(&event);
        }
        again.next = state.next; // what the header carries
        let fields = |s: &State| s.regs.iter().map(|r| r.journal_fields()).collect::<Vec<_>>();
        assert_eq!(fields(&again), fields(&state));
        assert_eq!(again.regs.iter().map(|r| r.num).collect::<Vec<_>>(), [101, 201]);
        assert_eq!(again.public_json(), state.public_json());
    }

    fn account(id: u32, username: &str, password: &str) -> Account {
        // Few rounds: the test checks that the hash survives, not that it is slow.
        let salt = format!("{:032x}", id);
        Account {
            id,
            username: username.to_string(),
            hash: accounts::hash_password(password, &salt, 1000),
            salt,
            rounds: 1000,
            jmbg: format!("{:013}", id),
            first: "Ana".to_string(),
            last: "Petrović".to_string(),
            email: format!("a{}{}example.rs", id, '@'),
            created: 1_800_000_000,
        }
    }

    /// Everything the server knows survives a rewrite at start and one while running: the
    /// registrations with VIP marks and edited values, the accounts with their passwords, the
    /// next start number of every race (also after a block wrapped), and the version.
    #[test]
    fn rewrite_keeps_the_state_and_the_version() {
        let dir = std::env::temp_dir().join(format!("d2-store-{}-rewrite", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        crypto::init().unwrap(); // a new journal's id is random; every Linux has /dev/urandom
        let path = dir.to_str().unwrap(); // temp_dir is valid UTF-8 here

        type Seen = (u64, String, [u16; 3], Vec<u16>, Vec<String>, Vec<String>);
        let seen = |app: &App| -> Seen {
            let state = app.state.read().unwrap();
            (
                app.journal.lock().unwrap().seq(),
                state.public_json().0,
                state.next,
                Race::ALL.iter().map(|r| state.next_number(*r)).collect(),
                state.regs.iter().map(|r| r.journal_fields()).collect(),
                state.accounts.iter().map(|a| a.journal_fields()).collect(),
            )
        };
        let before = {
            let app = open(path);
            let mut state = app.state.write().unwrap();
            for event in [
                Event::AccountCreated(account(1, "ana_90", "correct horse 1")),
                Event::Registered(reg(199, Race::Half)), // the counter wraps to 101
                Event::Registered(reg(101, Race::Half)),
                Event::Registered(reg(102, Race::Half)),
                Event::Cancelled { num: 102, at: 1_800_000_000 }, // the counter stays at 103
                Event::Registered(Registration { vip: true, ..reg(201, Race::Ten) }),
                Event::Edited { old: 201, new: 301, race: Race::Full, shirt: Shirt::XL },
                Event::Registered(reg(202, Race::Ten)),
                Event::Cancelled { num: 202, at: 1_800_000_000 }, // the 10 km counter stays at 203
                Event::AccountCreated(account(2, "bojan", "battery staple 2")),
            ] {
                app.commit(&mut state, &event).unwrap();
            }
            drop(state);
            seen(&app)
        };
        assert_eq!(before.0, 10);
        assert_eq!(before.3, [103, 203, 302], "the numbers a server without a rewrite gives");

        let app = open(path); // 10 records, 5 live: rewritten at start
        assert_eq!(app.journal.lock().unwrap().records(), 5);
        assert_eq!(seen(&app), before);
        let state = app.state.read().unwrap();
        assert!(accounts::password_matches(&state.accounts[1], "battery staple 2"));
        assert!(state.regs.iter().any(|r| r.num == 301 && r.vip && r.shirt == Shirt::XL));
        drop(state);
        // The next change gets the next version, as without the rewrite.
        let version = {
            let mut state = app.state.write().unwrap();
            app.commit(&mut state, &Event::Cancelled { num: 101, at: 1_800_000_000 }).unwrap();
            app.journal.lock().unwrap().seq()
        };
        assert_eq!(version, 11);

        // While running: register and cancel until COMPACT_AFTER dead records pile up.
        let mut state = app.state.write().unwrap();
        let mut most = 0;
        for _ in 0..COMPACT_AFTER {
            let num = state.next_number(Race::Ten);
            app.commit(&mut state, &Event::Registered(reg(num, Race::Ten))).unwrap();
            app.commit(&mut state, &Event::Cancelled { num, at: 1_800_000_000 }).unwrap();
            most = most.max(app.journal.lock().unwrap().records());
        }
        let records = app.journal.lock().unwrap().records();
        assert!(most < state.live() + COMPACT_AFTER, "rewritten as soon as {} records are dead", COMPACT_AFTER);
        assert!(records < 2 * COMPACT_AFTER, "the file was rewritten at least once: {}", records);
        drop(state);
        let running = seen(&app);
        assert_eq!(running.0, 11 + 2 * COMPACT_AFTER as u64);
        drop(app);
        assert_eq!(seen(&open(path)), running);
        let _ = fs::remove_dir_all(dir);
    }

    /// `poisoned()` sees a panic under each lock `App` holds itself; the sessions and the
    /// prepared responses have the same test in their own modules.
    #[test]
    fn a_panic_under_a_lock_is_detected() {
        let dir = std::env::temp_dir().join(format!("d2-store-{}-poison", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        crypto::init().unwrap(); // a new journal's id is random; every Linux has /dev/urandom
        let app = open(dir.to_str().unwrap()); // temp_dir is valid UTF-8 here
        assert!(!app.poisoned());

        // Each thread takes one lock and panics while holding it. `join` returns the panic as
        // an error, which is ignored: the poisoned lock is what is checked.
        std::thread::scope(|scope| {
            let _ = scope.spawn(|| {
                let _state = app.state.write().unwrap();
                panic!("a test panics while holding the state lock");
            }).join();
        });
        assert!(app.poisoned(), "state");
        app.state.clear_poison();
        assert!(!app.poisoned());

        std::thread::scope(|scope| {
            let _ = scope.spawn(|| {
                let _journal = app.journal.lock().unwrap();
                panic!("a test panics while holding the journal lock");
            }).join();
        });
        assert!(app.poisoned(), "journal");
        app.journal.clear_poison();
        assert!(!app.poisoned());

        std::thread::scope(|scope| {
            let _ = scope.spawn(|| {
                let _gate = app.hash_gate.lock().unwrap();
                panic!("a test panics while holding the password-hash gate");
            }).join();
        });
        assert!(app.poisoned(), "hash gate");
        drop(app);
        let _ = fs::remove_dir_all(dir);
    }

    /// Where the child process of the next test keeps its data. Read only by this test module;
    /// the server itself has no way to make a request panic.
    const CHILD_DIR: &str = "D2_TEST_POISON_DIR";

    /// The panic policy for a poisoned lock, end to end in a separate process (an abort would end
    /// the test run itself): the child registers three people, then a "request" panics between
    /// writing a journal line and changing the state, with the state lock held. The child must
    /// die of SIGABRT after printing the fatal line, and a restart on the same folder must bring
    /// back every acknowledged registration.
    #[test]
    fn a_panic_under_a_lock_stops_the_server_and_the_journal_brings_it_back() {
        use std::os::unix::process::ExitStatusExt;

        let dir = std::env::temp_dir().join(format!("d2-store-{}-abort", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        // The test executable runs only the ignored child test below. `ulimit -c 0` keeps the
        // abort from leaving a core dump behind.
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg("ulimit -c 0; exec \"$0\" \"$@\"")
            .arg(std::env::current_exe().unwrap()) // the test executable exists while it runs
            .args(["--exact", "store::tests::poisoned_child", "--ignored", "--nocapture", "--test-threads=1"])
            .env(CHILD_DIR, &dir)
            .output()
            .unwrap(); // `sh` exists on every Linux machine
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.signal(), Some(6), "the child must end with SIGABRT: {:?}\n{}", out.status, stderr);
        assert!(stderr.contains("a test request panics with the state lock held"), "{}", stderr);
        assert!(
            stderr.contains("fatal: a request panicked while changing shared state; stopping so that a restart replays the journal"),
            "{}",
            stderr
        );

        let app = open(dir.to_str().unwrap()); // temp_dir is valid UTF-8 here
        assert!(!app.poisoned());
        let state = app.state.read().unwrap();
        let nums: Vec<u16> = state.regs.iter().map(|r| r.num).collect();
        // 101 to 103 were acknowledged. 104 was synced to the journal before the panic, so the
        // replay applies it too: the journal, not the half-changed memory, is the truth.
        assert_eq!(nums, [101, 102, 103, 104]);
        drop(state);
        drop(app);
        let _ = fs::remove_dir_all(dir);
    }

    /// The child of the test above. Ignored in a normal run, and without `CHILD_DIR` it does
    /// nothing, so `--include-ignored` is harmless.
    #[test]
    #[ignore]
    fn poisoned_child() {
        let Ok(dir) = std::env::var(CHILD_DIR) else { return };
        crypto::init().unwrap(); // a new journal's id is random; every Linux has /dev/urandom
        let app = open(&dir);
        {
            let mut state = app.state.write().unwrap();
            for num in [101, 102, 103] {
                app.commit(&mut state, &Event::Registered(reg(num, Race::Half))).unwrap();
            }
        }
        // What the server does with a request that needs a helper, as `main` sets the helpers up,
        // with a handler that panics half-way through a change.
        let app = std::sync::Arc::new(app);
        let (handle_app, poison_app) = (std::sync::Arc::clone(&app), std::sync::Arc::clone(&app));
        let handle: crate::helpers::Handle = std::sync::Arc::new(move |_: &[u8], _: u64| -> crate::conns::Output {
            let _state = handle_app.state.write().unwrap();
            // The same journal took the three lines above, so this write succeeds as well.
            handle_app.log(&Event::Registered(reg(104, Race::Half))).unwrap();
            panic!("a test request panics with the state lock held");
        });
        let helpers = crate::helpers::Helpers::start(1, handle, std::sync::Arc::new(move || poison_app.poisoned()));
        let mailbox = std::sync::Arc::new(crate::helpers::Mailbox::new().unwrap()); // an eventfd, as at start
        let job = crate::helpers::Job { token: 1, request: Vec::new(), client: 1, reply_to: mailbox };
        assert!(helpers.submit(job).is_ok());
        // The helper aborts the process within milliseconds; this thread only waits for that.
        std::thread::sleep(std::time::Duration::from_secs(10));
        // Reached only if the policy failed to stop the process; the parent sees exit status 0.
    }

    #[test]
    fn json_escaping() {
        assert_eq!(json_escape("a\"b\\c\nd"), "a\\\"b\\\\c\\nd");
    }
}
