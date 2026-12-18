//! Calendar and offset checks retain the full fractional precision for ordering.
use super::McpTaskError;

// Normalized full-precision fractional spelling preserves timestamp ordering even
// beyond clock nanosecond precision. Trailing zeros have no semantic significance.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Timestamp {
    seconds: i64,
    fraction: String,
}

impl Timestamp {
    pub(super) fn nanos(&self) -> i128 {
        let mut nanos = 0i128;
        for at in 0..9 {
            nanos =
                nanos * 10 + i128::from(self.fraction.as_bytes().get(at).map_or(0, |b| b - b'0'));
        }
        i128::from(self.seconds) * 1_000_000_000 + nanos
    }
}

// RFC3339 with calendar validation and timezone offsets.
// No network date parser, locale dependence or unchecked server-time arithmetic.
pub(super) fn timestamp(input: &str) -> Result<Timestamp, McpTaskError> {
    let b = input.as_bytes();
    check_layout(input)?;
    let days = calendar(input)?;
    let seconds = clock(input)?;
    let (fraction, at) = fraction(input)?;
    let offset = offset(&b[at..])?;
    Ok(Timestamp {
        seconds: days * 86400 + seconds - offset,
        fraction,
    })
}

fn check_layout(input: &str) -> Result<(), McpTaskError> {
    let bad = || McpTaskError::InvalidResponse;
    let b = input.as_bytes();
    if !input.is_ascii()
        || b.len() < 20
        || b[4] != b'-'
        || b[7] != b'-'
        || !matches!(b[10], b'T' | b't')
        || b[13] != b':'
        || b[16] != b':'
    {
        return Err(bad());
    }
    Ok(())
}

fn number(digits: &[u8]) -> Result<i64, McpTaskError> {
    if !digits.iter().all(u8::is_ascii_digit) {
        return Err(McpTaskError::InvalidResponse);
    }
    Ok(digits.iter().fold(0, |n, b| n * 10 + i64::from(b - b'0')))
}

fn calendar(input: &str) -> Result<i64, McpTaskError> {
    let b = input.as_bytes();
    let year = number(&b[..4])?;
    let month = number(&b[5..7])?;
    let day = number(&b[8..10])?;
    if !(1..=month_length(year, month)?).contains(&day) {
        return Err(McpTaskError::InvalidResponse);
    }
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = month
        + if month > 2 {
            -3
        } else {
            9
        };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    Ok(days)
}

fn month_length(year: i64, month: i64) -> Result<i64, McpTaskError> {
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if leap {
                29
            } else {
                28
            }
        },
        _ => return Err(McpTaskError::InvalidResponse),
    };
    Ok(days)
}

fn clock(input: &str) -> Result<i64, McpTaskError> {
    let b = input.as_bytes();
    let hour = number(&b[11..13])?;
    let minute = number(&b[14..16])?;
    let second = number(&b[17..19])?;
    if hour > 23 || minute > 59 || second > 60 {
        return Err(McpTaskError::InvalidResponse);
    }
    Ok(hour * 3600 + minute * 60 + second)
}

fn fraction(input: &str) -> Result<(String, usize), McpTaskError> {
    let Some(tail) = input[19..].strip_prefix('.') else {
        return Ok((String::new(), 19));
    };
    let digits = tail.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 {
        return Err(McpTaskError::InvalidResponse);
    }
    Ok((tail[..digits].trim_end_matches('0').to_owned(), 20 + digits))
}

fn offset(zone: &[u8]) -> Result<i64, McpTaskError> {
    match zone {
        [b'Z' | b'z'] => Ok(0),
        [sign @ (b'+' | b'-'), _, _, b':', _, _] => {
            let h = number(&zone[1..3])?;
            let m = number(&zone[4..])?;
            if h > 23 || m > 59 {
                return Err(McpTaskError::InvalidResponse);
            }
            Ok((h * 60 + m)
                * 60
                * if *sign == b'+' {
                    1
                } else {
                    -1
                })
        },
        _ => Err(McpTaskError::InvalidResponse),
    }
}
