//! Registry timestamps are RFC 3339 in UTC. Nothing here needs time zones.

pub(crate) use crate::cache::unix_now;

const DAY: i64 = 86_400;
const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

/// Seconds since 1970, or nothing for text that is not a UTC timestamp.
pub(crate) fn parse_rfc3339(text: &str) -> Option<u64> {
    let (date, clock) = text.trim().split_once(['T', ' '])?;
    let mut date = date.splitn(3, '-').map(|part| part.parse::<i64>().ok());
    let (year, month, day) = (date.next()??, date.next()??, date.next()??);
    let clock = clock
        .strip_suffix('Z')
        .or_else(|| clock.strip_suffix("+00:00"))
        .unwrap_or(clock);
    let clock = clock.split_once('.').map_or(clock, |(whole, _)| whole);
    let mut clock = clock.splitn(3, ':').map(|part| part.parse::<i64>().ok());
    let (hour, minute, second) = (clock.next()??, clock.next()??, clock.next()??);
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || !(0..24).contains(&hour) {
        return None;
    }
    let days = days_from_civil(year, month, day);
    u64::try_from(days * DAY + hour * 3600 + minute * 60 + second).ok()
}

pub(crate) fn rfc3339(seconds: u64) -> String {
    let (year, month, day) = civil(seconds);
    let rest = seconds % DAY as u64;
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rest / 3600,
        rest / 60 % 60,
        rest % 60
    )
}

/// `3 December 2026`
pub(crate) fn plain_date(seconds: u64) -> String {
    let (year, month, day) = civil(seconds);
    format!("{day} {} {year}", MONTHS[(month - 1) as usize])
}

/// `3 hours`, `6 days`, `4 months`, `2 years`
pub(crate) fn plain_span(seconds: u64) -> String {
    let (count, unit) = match seconds {
        0..60 => return "less than a minute".to_string(),
        60..3_600 => (seconds / 60, "minute"),
        3_600..172_800 => (seconds / 3_600, "hour"),
        172_800..5_184_000 => (seconds / 86_400, "day"),
        5_184_000..63_072_000 => (seconds / 2_629_800, "month"),
        _ => (seconds / 31_557_600, "year"),
    };
    format!("{count} {unit}{}", if count == 1 { "" } else { "s" })
}

// Howard Hinnant's civil calendar algorithms
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let day_of_year = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

fn civil(seconds: u64) -> (i64, i64, i64) {
    let days = (seconds / DAY as u64) as i64 + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted + 2) / 5 + 1;
    let month = if shifted < 10 {
        shifted + 3
    } else {
        shifted - 9
    };
    (year_of_era + era * 400 + i64::from(month <= 2), month, day)
}

#[cfg(test)]
mod tests {
    use super::{parse_rfc3339, plain_date, plain_span, rfc3339};

    #[test]
    fn timestamps_round_trip_across_leap_years() {
        for text in [
            "1970-01-01T00:00:00Z",
            "2000-02-29T23:59:59Z",
            "2026-12-24T04:47:39Z",
            "2100-03-01T00:00:00Z",
        ] {
            assert_eq!(rfc3339(parse_rfc3339(text).unwrap()), text);
        }
        assert_eq!(
            parse_rfc3339("2026-12-24T04:47:39.123Z"),
            parse_rfc3339("2026-12-24T04:47:39+00:00")
        );
        assert_eq!(parse_rfc3339("yesterday"), None);
    }

    #[test]
    fn people_read_whole_units() {
        assert_eq!(plain_date(1_796_270_400), "3 December 2026");
        assert_eq!(plain_span(3 * 3_600), "3 hours");
        assert_eq!(plain_span(90 * 60), "1 hour");
        assert_eq!(plain_span(6 * 31_557_600 + 5), "6 years");
    }
}
