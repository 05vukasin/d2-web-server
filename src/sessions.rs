//! Login sessions: which browser is logged in as which account.
//!
//! Logging in creates a random token of 32 hex characters. The browser keeps it in the cookie
//! `s`, which scripts cannot read and which travels only to `/api/account/...`. The server keeps
//! only the SHA-256 of the token, so even a copy of the server's memory holds no usable cookie.
//!
//! Sessions live only in memory: a restart logs everybody out, and that is intended. Accounts
//! themselves are in the journal and survive.
//!
//! Looking a session up by the hash of the token is safe against timing attacks: a `HashMap`
//! compares keys with ordinary `==`, which stops at the first different byte, but the attacker
//! chooses the token, not its hash, so they cannot walk the hash towards a stored one byte by byte.

use std::collections::HashMap;
use std::io;
use std::sync::Mutex;

use crate::crypto;

/// A session lasts a week from the moment of logging in; the cookie gets the same `Max-Age`.
pub const SESSION_SECONDS: i64 = 7 * 86400;

/// At most this many live sessions per account (a phone, a laptop, ...). A fifth login pushes
/// out the oldest one, so one account cannot fill the server's memory with sessions.
const PER_ACCOUNT: usize = 4;

pub struct Sessions {
    /// sha256_hex(token) -> (account id, expiry in Unix seconds).
    map: Mutex<HashMap<String, (u32, i64)>>,
}

impl Sessions {
    pub fn new() -> Sessions {
        Sessions { map: Mutex::new(HashMap::new()) }
    }

    /// Starts a session for `account` and returns its token, which the server does not keep.
    /// Fails only if the operating system cannot give random bytes.
    pub fn create(&self, account: u32, now: i64) -> io::Result<String> {
        let token = crypto::random_hex(16)?;
        // Nothing below can panic while the lock is held, so the mutex is never poisoned.
        let mut map = self.map.lock().unwrap();
        // Forget sessions that have run out; this keeps the map from growing forever.
        map.retain(|_, (_, expiry)| *expiry > now);
        // This account's sessions, as (key, expiry).
        let own: Vec<(String, i64)> = map
            .iter()
            .filter(|(_, (id, _))| *id == account)
            .map(|(key, (_, expiry))| (key.clone(), *expiry))
            .collect();
        if own.len() >= PER_ACCOUNT {
            // The session that runs out first is the oldest one.
            if let Some((oldest, _)) = own.into_iter().min_by_key(|(_, expiry)| *expiry) {
                map.remove(&oldest);
            }
        }
        map.insert(crypto::sha256_hex(token.as_bytes()), (account, now + SESSION_SECONDS));
        Ok(token)
    }

    /// The account a token belongs to, if the session exists and has not run out.
    pub fn account(&self, token: &str, now: i64) -> Option<u32> {
        let map = self.map.lock().unwrap(); // never poisoned, see `create`
        match map.get(&crypto::sha256_hex(token.as_bytes())) {
            Some((account, expiry)) if *expiry > now => Some(*account),
            _ => None,
        }
    }

    /// True when a thread panicked while holding the map's lock (see `App::poisoned`).
    pub fn poisoned(&self) -> bool {
        self.map.is_poisoned()
    }

    /// Logging out: the token stops working at once, whatever the browser does with its cookie.
    pub fn end(&self, token: &str) {
        self.map.lock().unwrap().remove(&crypto::sha256_hex(token.as_bytes())); // never poisoned, see `create`
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_800_000_000;

    fn sessions() -> Sessions {
        crypto::init().unwrap(); // every Linux machine has /dev/urandom
        Sessions::new()
    }

    #[test]
    fn token_gives_the_account_until_it_expires() {
        let s = sessions();
        let token = s.create(7, NOW).unwrap();
        assert_eq!(token.len(), 32);
        assert_eq!(s.account(&token, NOW), Some(7));
        assert_eq!(s.account(&token, NOW + SESSION_SECONDS - 1), Some(7));
        assert_eq!(s.account(&token, NOW + SESSION_SECONDS), None);
        assert_eq!(s.account("0".repeat(32).as_str(), NOW), None);
    }

    #[test]
    fn ended_session_is_gone() {
        let s = sessions();
        let a = s.create(7, NOW).unwrap();
        let b = s.create(7, NOW).unwrap();
        s.end(&a);
        assert_eq!(s.account(&a, NOW), None);
        assert_eq!(s.account(&b, NOW), Some(7), "the account's other session stays");
        s.end(&a); // ending twice is harmless
    }

    #[test]
    fn a_panic_under_the_lock_is_detected() {
        let s = sessions();
        assert!(!s.poisoned());
        std::thread::scope(|scope| {
            let _ = scope.spawn(|| {
                let _map = s.map.lock().unwrap();
                panic!("a test panics while holding the sessions lock");
            }).join();
        });
        assert!(s.poisoned());
    }

    #[test]
    fn fifth_session_replaces_the_oldest() {
        let s = sessions();
        let tokens: Vec<String> = (0..4).map(|i| s.create(7, NOW + i).unwrap()).collect();
        let other = s.create(8, NOW).unwrap();
        let fifth = s.create(7, NOW + 10).unwrap();
        assert_eq!(s.account(&tokens[0], NOW + 10), None, "the oldest session was pushed out");
        for t in &tokens[1..] {
            assert_eq!(s.account(t, NOW + 10), Some(7));
        }
        assert_eq!(s.account(&fifth, NOW + 10), Some(7));
        assert_eq!(s.account(&other, NOW + 10), Some(8), "another account is not affected");
    }
}
