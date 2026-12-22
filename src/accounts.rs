//! User accounts: username and password rules, password hashing and the journal line.
//!
//! A password is never stored. Each account keeps a random salt and the PBKDF2-HMAC-SHA256 of
//! the password with that salt; logging in recomputes it and compares the two results.

// Used from the next task (#19, accounts in the store and the endpoints); remove it then.
#![allow(dead_code)]

use crate::crypto;
use crate::model::Registration;

/// Chained HMAC computations per password hash. Every guess of an attacker who steals the
/// accounts file costs this much work.
pub const PBKDF2_ROUNDS: u32 = 600_000;

/// An upper bound on the number of accounts, so the file and memory cannot grow without limit.
pub const MAX_ACCOUNTS: usize = 10_000;

#[derive(Clone, Debug)]
pub struct Account {
    pub id: u32,
    /// Already normalised by `normal_username`.
    pub username: String,
    /// 16 random bytes as 32 hex characters.
    pub salt: String,
    /// The rounds this hash was made with, so `PBKDF2_ROUNDS` can be raised later.
    pub rounds: u32,
    /// PBKDF2 result as 64 hex characters.
    pub hash: String,
    pub jmbg: String,
    pub first: String,
    pub last: String,
    pub email: String,
    /// When the account was made, in Unix seconds.
    pub created: i64,
}

/// Trims, lower-cases ASCII letters, then accepts 3 to 20 characters from `a-z`, `0-9` and `_`.
pub fn normal_username(s: &str) -> Option<String> {
    let name = s.trim().to_ascii_lowercase();
    let allowed = name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
    // All characters are ASCII once `allowed` holds, so the byte length is the character count.
    if allowed && (3..=20).contains(&name.len()) {
        Some(name)
    } else {
        None
    }
}

/// A password has 8 to 128 bytes. The upper bound keeps one hash from being made expensive.
pub fn valid_password(s: &str) -> bool {
    (8..=128).contains(&s.len())
}

/// Hex of PBKDF2-HMAC-SHA256 over the password bytes and the salt bytes (the decoded hex).
pub fn hash_password(password: &str, salt_hex: &str, rounds: u32) -> String {
    // A salt that is not valid hex can only come from a damaged file; its text is used as is,
    // so the function never fails and such an account simply never matches a real password.
    let salt = unhex(salt_hex).unwrap_or_else(|| salt_hex.as_bytes().to_vec());
    crypto::hex(&crypto::pbkdf2_sha256(password.as_bytes(), &salt, rounds))
}

/// Recomputes the hash with the account's salt and rounds and compares in constant time.
pub fn password_matches(account: &Account, password: &str) -> bool {
    crypto::same(&hash_password(password, &account.salt, account.rounds), &account.hash)
}

/// Hex text to bytes; `None` for an odd length or a character that is not a hex digit.
fn unhex(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 {
        return None;
    }
    let digit = |b: u8| (b as char).to_digit(16);
    s.as_bytes()
        .chunks(2)
        .map(|p| Some((digit(p[0])? * 16 + digit(p[1])?) as u8))
        .collect()
}

impl Account {
    pub fn full_name(&self) -> String {
        format!("{} {}", self.first, self.last)
    }

    /// A registration belongs to this account when the JMBG is the same and the e-mail is the
    /// same ignoring ASCII case.
    pub fn owns(&self, r: &Registration) -> bool {
        self.jmbg == r.jmbg && self.email.eq_ignore_ascii_case(&r.email)
    }

    /// One journal line: `A`, then the ten fields in the order of the struct, separated by tabs.
    pub fn to_journal(&self) -> String {
        format!(
            "A\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
            self.id,
            self.username,
            self.salt,
            self.rounds,
            self.hash,
            self.jmbg,
            self.first,
            self.last,
            self.email,
            self.created
        )
    }

    /// The reverse of `to_journal` (without the leading "A").
    pub fn from_journal(f: &[&str]) -> Option<Account> {
        if f.len() != 10 {
            return None;
        }
        Some(Account {
            id: f[0].parse().ok()?,
            username: f[1].to_string(),
            salt: f[2].to_string(),
            rounds: f[3].parse().ok()?,
            hash: f[4].to_string(),
            jmbg: f[5].to_string(),
            first: f[6].to_string(),
            last: f[7].to_string(),
            email: f[8].to_string(),
            created: f[9].parse().ok()?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Race, Shirt};

    /// Few rounds, so the unit tests stay fast; the real count is tested only by `hash_speed`.
    const TEST_ROUNDS: u32 = 1_000;

    fn sample(password: &str) -> Account {
        let salt = "00112233445566778899aabbccddeeff".to_string();
        Account {
            id: 7,
            username: "ana_90".to_string(),
            hash: hash_password(password, &salt, TEST_ROUNDS),
            salt,
            rounds: TEST_ROUNDS,
            jmbg: "0101990715557".to_string(),
            first: "Ana".to_string(),
            last: "Petrović".to_string(),
            email: "ana@example.rs".to_string(),
            created: 1_800_000_000,
        }
    }

    fn registration(jmbg: &str, email: &str) -> Registration {
        Registration {
            num: 101,
            race: Race::Half,
            shirt: Shirt::M,
            jmbg: jmbg.to_string(),
            first: "Ana".to_string(),
            last: "Petrović".to_string(),
            email: email.to_string(),
            created: 1_800_000_000,
            token_hash: "h".repeat(64),
            pay_ref: "ABCD1234".to_string(),
        }
    }

    #[test]
    fn username_rules() {
        assert_eq!(normal_username("Ana_90").as_deref(), Some("ana_90"));
        assert_eq!(normal_username("  Ana_90 ").as_deref(), Some("ana_90"));
        assert_eq!(normal_username("abc").as_deref(), Some("abc"));
        assert_eq!(normal_username(&"a".repeat(20)), Some("a".repeat(20)));
        assert_eq!(normal_username("ab"), None);
        assert_eq!(normal_username(&"a".repeat(21)), None);
        assert_eq!(normal_username("ana petrovic"), None);
        assert_eq!(normal_username("ana-90"), None);
        assert_eq!(normal_username("anač90"), None);
    }

    #[test]
    fn password_rules() {
        assert!(!valid_password(&"x".repeat(7)));
        assert!(valid_password(&"x".repeat(8)));
        assert!(valid_password(&"x".repeat(128)));
        assert!(!valid_password(&"x".repeat(129)));
    }

    #[test]
    fn journal_round_trip() {
        let acc = sample("correct horse");
        let line = acc.to_journal();
        assert!(line.starts_with("A\t"));
        let fields: Vec<&str> = line.split('\t').collect();
        assert_eq!(fields.len(), 11);
        let back = Account::from_journal(&fields[1..]).unwrap();
        assert_eq!(back.to_journal(), line);
        assert!(Account::from_journal(&fields[1..10]).is_none());
    }

    #[test]
    fn password_check() {
        let acc = sample("correct horse");
        assert_eq!(acc.salt.len(), 32);
        assert_eq!(acc.hash.len(), 64);
        assert!(password_matches(&acc, "correct horse"));
        assert!(!password_matches(&acc, "correct horsf"));
        assert!(!password_matches(&acc, ""));
    }

    #[test]
    fn ownership_needs_jmbg_and_email() {
        let acc = sample("correct horse");
        assert!(acc.owns(&registration("0101990715557", "ana@example.rs")));
        assert!(acc.owns(&registration("0101990715557", "ANA@Example.RS")));
        assert!(!acc.owns(&registration("1503950712045", "ana@example.rs")));
        assert!(!acc.owns(&registration("0101990715557", "ana@example.com")));
    }

    /// Run with `--ignored --nocapture` (in release) to see the cost of one real password hash.
    #[test]
    #[ignore]
    fn hash_speed() {
        crypto::init().unwrap(); // every Linux machine has /dev/urandom
        let salt = crypto::hex(&crypto::random_bytes(16).unwrap());
        let start = std::time::Instant::now();
        let hash = hash_password("correct horse", &salt, PBKDF2_ROUNDS);
        println!("one hash with {} rounds: {:?}", PBKDF2_ROUNDS, start.elapsed());
        assert_eq!(hash.len(), 64);
    }
}
