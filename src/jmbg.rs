//! JMBG, the 13-digit Serbian personal number: DDMMYYYRRBBBK.
//! Date of birth, region of birth, serial number and a control digit K.

use crate::date;

/// The date of birth from a valid JMBG, or `None` if the JMBG is not valid.
pub fn birth_date(jmbg: &str) -> Option<(i32, u32, u32)> {
    let b = jmbg.as_bytes();
    if b.len() != 13 || !b.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let d: Vec<u32> = b.iter().map(|c| (c - b'0') as u32).collect();

    if control_digit(&d[..12]) != d[12] {
        return None;
    }

    let day = d[0] * 10 + d[1];
    let month = d[2] * 10 + d[3];
    // Only three digits of the year are stored: 9xx means 19xx, anything else 2xxx.
    let yyy = (d[4] * 100 + d[5] * 10 + d[6]) as i32;
    let year = if yyy >= 900 { 1000 + yyy } else { 2000 + yyy };
    date::is_valid(year, month, day).then_some((year, month, day))
}

/// The control digit for the first 12 digits (a..l):
/// K = 11 - (7(a+g) + 6(b+h) + 5(c+i) + 4(d+j) + 3(e+k) + 2(f+l)) mod 11; 10 and 11 become 0.
pub fn control_digit(d: &[u32]) -> u32 {
    let weights = [7, 6, 5, 4, 3, 2, 7, 6, 5, 4, 3, 2];
    let sum: u32 = weights.iter().zip(d).map(|(w, x)| w * x).sum();
    let k = 11 - sum % 11;
    if k > 9 { 0 } else { k }
}

/// Full years of age on a given day.
pub fn age_on(birth: (i32, u32, u32), on: (i32, u32, u32)) -> i32 {
    let mut age = on.0 - birth.0;
    if (on.1, on.2) < (birth.1, birth.2) {
        age -= 1;
    }
    age
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_digit_is_checked() {
        assert_eq!(birth_date("0101990715557"), Some((1990, 1, 1)));
        assert_eq!(birth_date("0101990715558"), None); // wrong control digit
        assert_eq!(birth_date("3102990715557"), None); // 31 February
        assert_eq!(birth_date("abc"), None);
    }

    #[test]
    fn age_counts_full_years() {
        assert_eq!(age_on((2009, 4, 17), (2027, 4, 17)), 18);
        assert_eq!(age_on((2009, 4, 18), (2027, 4, 17)), 17);
    }
}
