//! Reading and writing durations and percentages.

use std::time::Duration;

/// A duration such as `90`, `90s`, `500ms`, `5m`, `1h30m`, or `2d`. A bare number is seconds.
pub fn duration(text: &str) -> Result<Duration, String> {
    let wrong = || format!("{text} is not a duration such as 30s, 5m, or 1h30m");
    let text = text.trim();
    if let Ok(seconds) = text.parse::<f64>() {
        return seconds_to_duration(seconds).ok_or_else(wrong);
    }
    let mut seconds = 0.0;
    let mut rest = text;
    while !rest.is_empty() {
        let digits = rest
            .find(|c: char| !(c.is_ascii_digit() || c == '.'))
            .ok_or_else(wrong)?;
        let unit = rest[digits..]
            .find(|c: char| c.is_ascii_digit() || c == '.')
            .map_or(rest.len(), |at| digits + at);
        let value: f64 = rest[..digits].parse().map_err(|_| wrong())?;
        let scale = match &rest[digits..unit] {
            "ms" => 0.001,
            "s" => 1.0,
            "m" => 60.0,
            "h" => 3600.0,
            "d" => 86400.0,
            _ => return Err(wrong()),
        };
        seconds += value * scale;
        rest = &rest[unit..];
    }
    match text.is_empty() {
        true => Err(wrong()),
        false => seconds_to_duration(seconds).ok_or_else(wrong),
    }
}

fn seconds_to_duration(seconds: f64) -> Option<Duration> {
    Duration::try_from_secs_f64(seconds).ok()
}

/// A percentage from 0 to 100, as `10%` or `10`.
pub fn percent(text: &str) -> Result<f64, String> {
    let value: f64 = text
        .trim()
        .trim_end_matches('%')
        .parse()
        .map_err(|_| format!("{text} is not a percentage such as 10%"))?;
    match (0.0..=100.0).contains(&value) {
        true => Ok(value),
        false => Err(format!("{text} is not between 0% and 100%")),
    }
}

/// A duration as people read it, as in `45s`, `2m13s`, or `1h02m`.
pub fn duration_text(d: Duration) -> String {
    if d < Duration::from_secs(1) && !d.is_zero() {
        return format!("{}ms", d.subsec_millis());
    }
    let seconds = d.as_secs_f64().round() as u64;
    match seconds {
        0..60 => format!("{seconds}s"),
        60..3600 => format!("{}m{:02}s", seconds / 60, seconds % 60),
        _ => format!("{}h{:02}m", seconds / 3600, seconds % 3600 / 60),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_take_units_and_combinations() {
        let secs = |s: f64| Duration::from_secs_f64(s);
        assert_eq!(duration("90").unwrap(), secs(90.0));
        assert_eq!(duration("1.5").unwrap(), secs(1.5));
        assert_eq!(duration("500ms").unwrap(), secs(0.5));
        assert_eq!(duration("30s").unwrap(), secs(30.0));
        assert_eq!(duration("5m").unwrap(), secs(300.0));
        assert_eq!(duration("1h30m").unwrap(), secs(5400.0));
        assert_eq!(duration("2d").unwrap(), secs(172800.0));
        for bad in ["", "m", "5x", "5 m", "-5s", "1h-3m", "s5"] {
            assert!(duration(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn percentages_stay_between_0_and_100() {
        assert_eq!(percent("10%").unwrap(), 10.0);
        assert_eq!(percent("2.5").unwrap(), 2.5);
        assert!(percent("101%").is_err());
        assert!(percent("-1").is_err());
        assert!(percent("ten").is_err());
    }

    #[test]
    fn durations_print_short() {
        assert_eq!(duration_text(Duration::from_millis(250)), "250ms");
        assert_eq!(duration_text(Duration::from_secs(45)), "45s");
        assert_eq!(duration_text(Duration::from_millis(1990)), "2s");
        assert_eq!(duration_text(Duration::ZERO), "0s");
        assert_eq!(duration_text(Duration::from_secs(133)), "2m13s");
        assert_eq!(duration_text(Duration::from_secs(3720)), "1h02m");
    }
}
