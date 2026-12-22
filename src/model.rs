//! The domain: races, shirts and a registration, with the rules that do not depend on the server.

use crate::{date, jmbg};

/// Every race has this many VIP places on top of its regular ones (`Race::capacity`). Only a
/// logged-in user can take one. The two kinds are counted separately: a full VIP pool does not
/// touch the regular places, and a full race of regular places leaves the VIP ones free.
pub const VIP_PLACES: usize = 5;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Race {
    Half,
    Ten,
    Full,
}

impl Race {
    pub const ALL: [Race; 3] = [Race::Half, Race::Ten, Race::Full];

    pub fn idx(self) -> usize {
        self as usize
    }

    pub fn from_idx(i: usize) -> Option<Race> {
        Race::ALL.get(i).copied()
    }

    /// The front end and the API name a race by its length: "21", "10", "42".
    pub fn km(self) -> &'static str {
        match self {
            Race::Half => "21",
            Race::Ten => "10",
            Race::Full => "42",
        }
    }

    pub fn from_km(km: &str) -> Option<Race> {
        Race::ALL.into_iter().find(|r| r.km() == km)
    }

    /// The regular places. The VIP places (`VIP_PLACES`) come on top of these.
    pub fn capacity(self) -> usize {
        match self {
            Race::Half => 30,
            Race::Ten => 40,
            Race::Full => 20,
        }
    }

    /// The size of one pool of the race: its VIP places when `vip`, its regular places otherwise.
    pub fn places(self, vip: bool) -> usize {
        if vip { VIP_PLACES } else { self.capacity() }
    }

    /// Start in Belgrade local time: (year, month, day, hour, minute).
    pub fn start_local(self) -> (i32, u32, u32, u32, u32) {
        match self {
            Race::Half => (2027, 4, 17, 9, 0),
            Race::Ten => (2027, 4, 17, 18, 0),
            Race::Full => (2027, 4, 18, 8, 0),
        }
    }

    /// Start as Unix seconds.
    pub fn start(self) -> i64 {
        let (y, m, d, h, min) = self.start_local();
        date::local_to_unix(y, m, d, h, min)
    }

    /// The moment registering, editing and cancelling close for this race: 48 hours before the
    /// start. Every rule of `src/store.rs` that changes a registration asks `is_open`, so all
    /// three close at this one moment.
    pub fn closes(self) -> i64 {
        self.start() - 48 * 3600
    }

    /// Registering (and changing or cancelling) closes 48 hours before the start.
    pub fn is_open(self, now: i64) -> bool {
        now < self.closes()
    }

    /// The day of the race, for the rule "one registration per day".
    pub fn day(self) -> (i32, u32, u32) {
        let (y, m, d, _, _) = self.start_local();
        (y, m, d)
    }

    /// Start numbers: half marathon from 101, 10 km from 201, marathon from 301.
    pub fn first_number(self) -> u16 {
        (self.idx() as u16 + 1) * 100 + 1
    }

    /// The last number of the race's block of 99: 199, 299, 399.
    pub fn last_number(self) -> u16 {
        self.first_number() + 98
    }
}

/// The moment the public state becomes final: the last race has closed (`Race::closes`), so
/// nothing public can change any more (docs/STATE-PROTOCOL.md, "The final state"). Today that is
/// the marathon's, 2027-04-16 08:00 in Belgrade (06:00 UTC), Unix 1807855200.
pub fn final_at() -> i64 {
    Race::ALL.iter().map(|r| r.closes()).max().unwrap_or(0) // ALL is never empty
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Shirt {
    S,
    M,
    L,
    XL,
}

impl Shirt {
    pub fn parse(s: &str) -> Option<Shirt> {
        match s {
            "S" => Some(Shirt::S),
            "M" => Some(Shirt::M),
            "L" => Some(Shirt::L),
            "XL" => Some(Shirt::XL),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Shirt::S => "S",
            Shirt::M => "M",
            Shirt::L => "L",
            Shirt::XL => "XL",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Registration {
    /// Start number.
    pub num: u16,
    pub race: Race,
    pub shirt: Shirt,
    pub jmbg: String,
    pub first: String,
    pub last: String,
    pub email: String,
    /// When the registration was made, in Unix seconds.
    pub created: i64,
    /// SHA-256 of the cancellation token. Only the runner holds the token itself.
    pub token_hash: String,
    /// Payment reference for the cash desk (it goes into the QR code).
    pub pay_ref: String,
    /// A VIP place (the VIP start package) instead of a regular one. Chosen when registering
    /// and never changed afterwards, not even by an edit; a registration without an account is
    /// always regular. It does not change the fee, which depends only on the age on race day.
    pub vip: bool,
}

impl Registration {
    pub fn full_name(&self) -> String {
        format!("{} {}", self.first, self.last)
    }

    /// The entry fee is paid by runners aged 18 to 70, counted on the day of the race.
    pub fn pays_fee(&self) -> bool {
        match jmbg::birth_date(&self.jmbg) {
            Some(birth) => (18..=70).contains(&jmbg::age_on(birth, self.race.day())),
            None => true,
        }
    }

    /// `open` while it can still be changed, `locked` in the last 48 hours, `finished` after the start.
    pub fn status(&self, now: i64) -> &'static str {
        if self.race.is_open(now) {
            "open"
        } else if now < self.race.start() {
            "locked"
        } else {
            "finished"
        }
    }

    /// The eleven fields of a registration joined by tabs, in the order `from_journal` reads
    /// them. The last one, `1` for VIP and `0` for regular, was added after the first ten.
    pub fn journal_fields(&self) -> String {
        format!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
            self.num,
            self.race.idx(),
            self.shirt.as_str(),
            self.jmbg,
            self.first,
            self.last,
            self.email,
            self.created,
            self.token_hash,
            self.pay_ref,
            if self.vip { "1" } else { "0" }
        )
    }

    /// The reverse of `journal_fields`. A line with only the first ten fields was written before
    /// VIP places existed; such a registration is regular, so journals of older servers still load.
    pub fn from_journal(f: &[&str]) -> Option<Registration> {
        let vip = match f.len() {
            10 => false,
            11 => match f[10] {
                "0" => false,
                "1" => true,
                _ => return None,
            },
            _ => return None,
        };
        Some(Registration {
            num: f[0].parse().ok()?,
            race: Race::from_idx(f[1].parse().ok()?)?,
            shirt: Shirt::parse(f[2])?,
            jmbg: f[3].to_string(),
            first: f[4].to_string(),
            last: f[5].to_string(),
            email: f[6].to_string(),
            created: f[7].parse().ok()?,
            token_hash: f[8].to_string(),
            pay_ref: f[9].to_string(),
            vip,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(jmbg: &str, race: Race) -> Registration {
        Registration {
            num: 101,
            race,
            shirt: Shirt::M,
            jmbg: jmbg.to_string(),
            first: "Ana".to_string(),
            last: "Petrović".to_string(),
            email: "ana@example.rs".to_string(),
            created: 1_800_000_000,
            token_hash: "h".repeat(64),
            pay_ref: "ABCD1234".to_string(),
            vip: false,
        }
    }

    #[test]
    fn journal_round_trip() {
        let regular = sample("0101990715557", Race::Full);
        let vip = Registration { vip: true, ..sample("0101990715557", Race::Half) };
        for reg in [regular, vip] {
            let line = reg.journal_fields();
            assert!(line.ends_with(if reg.vip { "\t1" } else { "\t0" }));
            let fields: Vec<&str> = line.split('\t').collect();
            let back = Registration::from_journal(&fields).unwrap();
            assert_eq!(back.vip, reg.vip);
            assert_eq!(back.journal_fields(), line);
        }
    }

    /// A line written before VIP places existed has ten fields and reads as a regular place;
    /// an eleventh field other than `0` or `1`, or a twelfth field, is refused.
    #[test]
    fn old_journal_line_reads_as_regular() {
        let line = sample("0101990715557", Race::Full).journal_fields();
        let fields: Vec<&str> = line.split('\t').collect();
        let old = Registration::from_journal(&fields[..10]).unwrap();
        assert!(!old.vip);
        assert_eq!(old.journal_fields(), line, "written back with the new field, as regular");
        let mut bad = fields.clone();
        bad[10] = "2";
        assert!(Registration::from_journal(&bad).is_none());
        let mut long = fields.clone();
        long.push("0");
        assert!(Registration::from_journal(&long).is_none());
    }

    #[test]
    fn fee_depends_on_age_on_race_day() {
        assert!(sample("0101990715557", Race::Half).pays_fee()); // born 1990
        assert!(!sample("1503950712045", Race::Half).pays_fee()); // born 1950: 77 on race day
    }

    #[test]
    fn status_follows_the_48_hour_rule() {
        let reg = sample("0101990715557", Race::Half);
        let start = Race::Half.start();
        assert_eq!(reg.status(start - 49 * 3600), "open");
        assert_eq!(reg.status(start - 47 * 3600), "locked");
        assert_eq!(reg.status(start + 1), "finished");
    }

    /// A valid JMBG for a birth date: DDMMYYY, region 71, serial 000, then the control digit.
    fn jmbg_born(d: u32, m: u32, y: u32) -> String {
        let first12 = format!("{:02}{:02}{:03}71000", d, m, y % 1000);
        let digits: Vec<u32> = first12.bytes().map(|c| (c - b'0') as u32).collect();
        format!("{}{}", first12, jmbg::control_digit(&digits))
    }

    #[test]
    fn fee_boundaries_on_race_day() {
        // The half marathon is on 2027-04-17, the marathon on 2027-04-18.
        assert!(sample(&jmbg_born(17, 4, 2009), Race::Half).pays_fee()); // 18 that day
        assert!(!sample(&jmbg_born(18, 4, 2009), Race::Half).pays_fee()); // still 17
        assert!(sample(&jmbg_born(18, 4, 2009), Race::Full).pays_fee()); // 18 on the marathon day
        assert!(sample(&jmbg_born(18, 4, 1956), Race::Half).pays_fee()); // still 70
        assert!(!sample(&jmbg_born(17, 4, 1956), Race::Half).pays_fee()); // 71 that day
    }

    #[test]
    fn number_ranges_do_not_overlap() {
        for pair in Race::ALL.windows(2) {
            assert!(pair[0].first_number() <= pair[0].last_number());
            assert!(pair[0].last_number() < pair[1].first_number());
        }
        assert_eq!(Race::Full.last_number(), 399);
    }

    #[test]
    fn every_race_fits_its_number_range() {
        // Each race has a block of 99 numbers for its regular and its VIP places together; more
        // places than that would need a number twice. `store::State::next_number` relies on
        // fewer than 99, so that a free number always exists.
        for race in Race::ALL {
            let all = race.places(false) + race.places(true);
            assert!(all <= (race.last_number() - race.first_number() + 1) as usize);
            assert!(all < 99);
        }
    }
}
