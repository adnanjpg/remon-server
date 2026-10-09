//! The time window a history endpoint reads: `span` (a relative window
//! ending now) or `start`/`end` (unix seconds).
//!
//! `span` lets the server's clock decide "now". A client computing
//! `start = now - 1h` itself shifts the window by however far its own clock
//! is off, which on a phone can be minutes.

use crate::error::{AppError, AppResult};

/// Parse `30m`, `1h`, `24h`, `7d`, `60s`, or raw seconds.
pub fn parse_span(s: &str) -> AppResult<i64> {
    let s = s.trim();
    let (num_part, mult) = match s.chars().last() {
        Some('s') | Some('S') => (&s[..s.len() - 1], 1i64),
        Some('m') | Some('M') => (&s[..s.len() - 1], 60),
        Some('h') | Some('H') => (&s[..s.len() - 1], 3600),
        Some('d') | Some('D') => (&s[..s.len() - 1], 86400),
        Some(c) if c.is_ascii_digit() => (s, 1),
        _ => return Err(AppError::BadRequest(format!("invalid span '{}'", s))),
    };
    let n: i64 = num_part
        .parse()
        .map_err(|_| AppError::BadRequest(format!("invalid span '{}'", s)))?;
    if n <= 0 {
        return Err(AppError::BadRequest("span must be > 0".into()));
    }
    n.checked_mul(mult)
        .ok_or_else(|| AppError::BadRequest(format!("span too large: {}", s)))
}

/// `span` XOR `start`/`end` → `(start, end)`. With neither, the last
/// `default_secs` up to now; `end` alone defaults `start` the same way.
pub fn resolve(
    span: Option<&str>,
    start: Option<i64>,
    end: Option<i64>,
    default_secs: i64,
) -> AppResult<(i64, i64)> {
    if span.is_some() && (start.is_some() || end.is_some()) {
        return Err(AppError::BadRequest(
            "use either `span` or `start`/`end`, not both".into(),
        ));
    }
    let now = chrono::Utc::now().timestamp();
    let (start, end) = match span {
        Some(s) => (now - parse_span(s)?, now),
        None => {
            let end = end.unwrap_or(now);
            (start.unwrap_or(end - default_secs), end)
        }
    };
    if end < start {
        return Err(AppError::BadRequest("end must be >= start".into()));
    }
    Ok((start, end))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spans_parse_with_and_without_a_unit() {
        assert_eq!(parse_span("90").unwrap(), 90);
        assert_eq!(parse_span("30m").unwrap(), 1800);
        assert_eq!(parse_span("24h").unwrap(), 86_400);
        assert_eq!(parse_span("7D").unwrap(), 604_800);
        assert!(parse_span("0h").is_err());
        assert!(parse_span("1w").is_err());
        assert!(parse_span("h").is_err());
    }

    #[test]
    fn a_span_ends_now() {
        let (start, end) = resolve(Some("1h"), None, None, 60).unwrap();
        assert_eq!(end - start, 3600);
        assert!((chrono::Utc::now().timestamp() - end).abs() <= 1);
    }

    #[test]
    fn span_and_start_end_are_exclusive() {
        assert!(resolve(Some("1h"), Some(0), None, 60).is_err());
        assert!(resolve(Some("1h"), None, Some(0), 60).is_err());
    }

    #[test]
    fn explicit_bounds_and_defaults() {
        assert_eq!(resolve(None, Some(10), Some(20), 60).unwrap(), (10, 20));
        assert_eq!(resolve(None, None, Some(100), 60).unwrap(), (40, 100));
        assert!(resolve(None, Some(20), Some(10), 60).is_err());
    }
}
