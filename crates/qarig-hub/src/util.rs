//! Small helpers shared by the hub's modules.

use std::time::{SystemTime, UNIX_EPOCH};

use qarig_protocol::Timestamp;
use serde::Serialize;
use serde::de::DeserializeOwned;

/// The hub's clock: milliseconds since the Unix epoch.
pub(crate) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// A timestamp from milliseconds since the Unix epoch (the epoch itself if out of range).
pub(crate) fn ts(ms: i64) -> Timestamp {
    Timestamp::from_unix_millis(ms)
        .or_else(|_| Timestamp::from_unix_millis(0))
        .unwrap_or_else(|_| Timestamp::now())
}

/// Milliseconds since the Unix epoch of a timestamp, saturated to `i64`.
pub(crate) fn ms_of(timestamp: &Timestamp) -> i64 {
    i64::try_from(timestamp.unix_millis()).unwrap_or(i64::MAX)
}

/// The JSON string a unit enum variant serialises to (`agent_error`), or an empty string.
pub(crate) fn enum_str<T: Serialize>(value: &T) -> String {
    match serde_json::to_value(value) {
        Ok(serde_json::Value::String(text)) => text,
        _ => String::new(),
    }
}

/// Parses a unit enum variant from its JSON string.
pub(crate) fn parse_enum<T: DeserializeOwned>(text: &str) -> Option<T> {
    serde_json::from_value(serde_json::Value::String(text.to_owned())).ok()
}

/// 32 random bytes as 64 lowercase hexadecimal characters.
pub(crate) fn random_hex32() -> String {
    let mut bytes = [0u8; 32];
    rand::fill(&mut bytes[..]);
    hex::encode(bytes)
}

/// Compares two secrets in constant time (their lengths are not secret).
pub(crate) fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    use subtle::ConstantTimeEq;
    a.len() == b.len() && bool::from(a.ct_eq(b))
}

/// Cuts `text` to at most `max` bytes at a character boundary.
pub(crate) fn cut(text: &str, max: usize) -> (String, bool) {
    if text.len() <= max {
        return (text.to_owned(), false);
    }
    let mut end = max;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    (text[..end].to_owned(), true)
}

/// What the first line of a command's result ends with when only the end of the output follows it.
const END_ONLY: &str = " (the end of the output)";

/// Cuts what a command's result says, how it ended and below that its output, to at most `max` bytes:
/// the first line and the end stay, where tests and builds say how it went.
pub(crate) fn cut_output(text: &str, max: usize) -> (String, bool) {
    if text.len() <= max {
        return (text.to_owned(), false);
    }
    let first = text.lines().next().unwrap_or_default();
    let (first, _) = cut(first.trim_end_matches(END_ONLY), max / 4);
    let mut out = format!("{first}{END_ONLY}\n\n");
    let room = max.saturating_sub(out.len());
    let mut start = text.len() - room;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    // From the start of a line, unless that one line is most of it.
    if let Some(at) = text[start..].find('\n').filter(|at| *at < room / 2) {
        start += at + 1;
    }
    out.push_str(&text[start..]);
    (out, true)
}

/// Converts an unsigned value to `i64` for SQLite, saturating.
pub(crate) fn i64_of(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

/// Converts an `i64` from SQLite to `u64`, clamping negative values to 0.
pub(crate) fn u64_of(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0)
}

/// Converts an `i64` from SQLite to `u32`, clamping.
pub(crate) fn u32_of(value: i64) -> u32 {
    u32::try_from(value.max(0)).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use qarig_protocol::domain::Outcome;

    use super::*;

    #[test]
    fn enums_round_trip_through_strings() {
        assert_eq!(enum_str(&Outcome::AgentError), "agent_error");
        assert_eq!(
            parse_enum::<Outcome>("agent_error"),
            Some(Outcome::AgentError)
        );
        assert_eq!(parse_enum::<Outcome>("exploded"), None);
    }

    #[test]
    fn cut_respects_character_boundaries() {
        assert_eq!(cut("héllo", 2), ("h".to_owned(), true));
        assert_eq!(cut("abc", 5), ("abc".to_owned(), false));
    }

    #[test]
    fn of_a_commands_output_the_end_stays() {
        let lines: String = (0..500).map(|n| format!("line {n} é\n")).collect();
        for first in ["exit code 1", "exit code 1 (the end of the output)"] {
            let text = format!("{first}\n\n{lines}458 passed");
            let (short, was_cut) = cut_output(&text, 1000);
            assert!(
                was_cut && short.len() <= 1000 && short.len() > 900,
                "{}",
                short.len()
            );
            assert!(short.starts_with("exit code 1 (the end of the output)\n\nline 4"));
            assert!(short.ends_with("line 499 é\n458 passed"), "{short}");
        }
        assert_eq!(
            cut_output("exit code 0\n\nok", 1000),
            ("exit code 0\n\nok".to_owned(), false)
        );
        // One long line.
        let (short, _) = cut_output(&format!("exit code 0\n\n{}é!", "é".repeat(2000)), 1001);
        assert!(short.len() <= 1001 && short.ends_with("éé!"));
    }

    #[test]
    fn constant_time_comparison() {
        assert!(ct_eq(b"abc", b"abc"));
        assert!(!ct_eq(b"abc", b"abd"));
        assert!(!ct_eq(b"abc", b"ab"));
    }
}
