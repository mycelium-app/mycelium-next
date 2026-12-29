//! The limits of a goal, as people type and read them.

const MINUTE: u64 = 60_000;
const HOUR: u64 = 60 * MINUTE;

/// Reads "2h", "90m" or "1h 30m" as milliseconds. Empty is no limit.
pub fn read_time(text: &str) -> Result<Option<u64>, &'static str> {
    const WRONG: &str = "Enter a time such as 2h or 90m";
    let text: String = text.split_whitespace().collect();
    if text.is_empty() {
        return Ok(None);
    }

    let mut total = 0_u64;
    let mut number = String::new();
    for letter in text.to_lowercase().chars() {
        let unit = match letter {
            '0'..='9' => {
                number.push(letter);
                continue;
            }
            'm' => MINUTE,
            'h' => HOUR,
            'd' => 24 * HOUR,
            _ => return Err(WRONG),
        };
        let count: u64 = number.parse().map_err(|_| WRONG)?;
        let part = count.checked_mul(unit).ok_or(WRONG)?;
        total = total.checked_add(part).ok_or(WRONG)?;
        number.clear();
    }

    if !number.is_empty() || total == 0 {
        return Err(WRONG);
    }

    Ok(Some(total))
}

/// Reads "5M", "500k" or "20000". Empty is no limit.
pub fn read_tokens(text: &str) -> Result<Option<u64>, &'static str> {
    const WRONG: &str = "Enter a number of tokens such as 5M or 500k";
    let text = text.trim().to_lowercase();
    if text.is_empty() {
        return Ok(None);
    }

    let (number, unit) = match text.strip_suffix(['k', 'm']) {
        Some(number) if text.ends_with('k') => (number, 1_000),
        Some(number) => (number, 1_000_000),
        None => (text.as_str(), 1),
    };
    let count: u64 = number.trim().parse().map_err(|_| WRONG)?;
    match count.checked_mul(unit) {
        Some(tokens) if tokens > 0 => Ok(Some(tokens)),
        _ => Err(WRONG),
    }
}

/// Reads "80%" or "80". Empty is no limit.
pub fn read_percent(text: &str) -> Result<Option<u8>, &'static str> {
    let text = text.trim().trim_end_matches('%').trim_end();
    if text.is_empty() {
        return Ok(None);
    }

    match text.parse() {
        Ok(percent @ 1..=100) => Ok(Some(percent)),
        _ => Err("Enter a percentage from 1 to 100"),
    }
}

/// "2h", "90m" or "1h 30m", as [`read_time`] reads it.
pub fn typed_time(time: u64) -> String {
    match (time / HOUR, time % HOUR / MINUTE) {
        (0, minutes) => format!("{minutes}m"),
        (hours, 0) => format!("{hours}h"),
        (hours, minutes) => format!("{hours}h {minutes}m"),
    }
}

/// "5M", "500k" or "1234", as [`read_tokens`] reads it.
pub fn typed_tokens(tokens: u64) -> String {
    if tokens.is_multiple_of(1_000_000) {
        format!("{}M", tokens / 1_000_000)
    } else if tokens.is_multiple_of(1_000) {
        format!("{}k", tokens / 1_000)
    } else {
        tokens.to_string()
    }
}

/// "1 h 10 min", "2 h" or "5 min".
pub fn shown_time(time: u64) -> String {
    match (time / HOUR, time % HOUR / MINUTE) {
        (0, minutes) => format!("{minutes} min"),
        (hours, 0) => format!("{hours} h"),
        (hours, minutes) => format!("{hours} h {minutes} min"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_time_can_have_several_units() {
        assert_eq!(read_time("2h"), Ok(Some(2 * HOUR)));
        assert_eq!(read_time(" 1H 30m "), Ok(Some(90 * MINUTE)));
        assert_eq!(read_time("1d"), Ok(Some(24 * HOUR)));
        assert_eq!(read_time(""), Ok(None));
        for wrong in ["2", "h", "2 hours", "0m", "99999999999999999999h", "-1h"] {
            assert!(read_time(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn tokens_can_be_thousands_or_millions() {
        assert_eq!(read_tokens("5M"), Ok(Some(5_000_000)));
        assert_eq!(read_tokens("500k"), Ok(Some(500_000)));
        assert_eq!(read_tokens("20000"), Ok(Some(20_000)));
        assert_eq!(read_tokens(" "), Ok(None));
        for wrong in ["M", "0", "1.5M", "many"] {
            assert!(read_tokens(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn a_percentage_is_never_over_100() {
        assert_eq!(read_percent("80%"), Ok(Some(80)));
        assert_eq!(read_percent("100"), Ok(Some(100)));
        assert_eq!(read_percent(""), Ok(None));
        for wrong in ["0", "101", "300", "half"] {
            assert!(read_percent(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn what_is_shown_for_editing_reads_as_the_same() {
        for time in [5 * MINUTE, HOUR, 90 * MINUTE] {
            assert_eq!(read_time(&typed_time(time)), Ok(Some(time)));
        }

        for tokens in [1_234, 500_000, 5_000_000] {
            assert_eq!(read_tokens(&typed_tokens(tokens)), Ok(Some(tokens)));
        }

        assert_eq!(shown_time(70 * MINUTE), "1 h 10 min");
    }
}
