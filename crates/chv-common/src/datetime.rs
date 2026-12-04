//! RFC 3339 helpers for the workspace's [`time::OffsetDateTime`] instants.
//!
//! SQLite timestamp columns hold RFC 3339 text. Legacy rows use a `+00:00`
//! offset while new rows use `Z`; both spell the same UTC instant and both
//! parse through [`Rfc3339`]. Keeping formatting and parsing in one place
//! means the API, store, and tests cannot drift on the wire representation.

use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

/// Format an instant as RFC 3339 in UTC (for example
/// `2026-06-13T10:00:00Z`).
///
/// `time` trims trailing fractional zeros, so `...00.500Z` becomes
/// `...00.5Z`; that is still RFC 3339 and denotes the same instant.
pub fn format_rfc3339(value: OffsetDateTime) -> String {
    // Normalize the offset as well as the instant. SQLite stores these as
    // text and compares them lexicographically, so a non-UTC offset would
    // sort incorrectly against the `Z` rows the schema uses.
    let value = value.to_offset(time::UtcOffset::UTC);
    match value.format(&Rfc3339) {
        Ok(text) => text,
        // `OffsetDateTime` values are always formattable; keep the fallback
        // lossless rather than panicking if an upstream invariant changes.
        Err(_) => value.to_string(),
    }
}

/// Format an instant as RFC 3339 with second precision, discarding any
/// subsecond component. Used by fields and SQLite columns whose historical
/// shape was second-granularity.
pub fn format_rfc3339_seconds(value: OffsetDateTime) -> String {
    let truncated = value.replace_nanosecond(0).unwrap_or(value);
    format_rfc3339(truncated)
}

/// Parse an RFC 3339 timestamp, accepting both `Z` and numeric offsets.
pub fn parse_rfc3339(value: &str) -> Result<OffsetDateTime, time::error::Parse> {
    OffsetDateTime::parse(value, &Rfc3339)
}

/// Milliseconds since the Unix epoch.
///
/// Control-plane wire/storage fields use signed millisecond timestamps.
/// Current-era instants are positive, so truncating division is lossless
/// for every timestamp CHV can currently represent.
pub fn unix_timestamp_millis(value: OffsetDateTime) -> i64 {
    (value.unix_timestamp_nanos() / 1_000_000) as i64
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::datetime;

    #[test]
    fn formats_utc_with_z() {
        let instant = datetime!(2026-06-13 10:00:00 UTC);
        assert_eq!(format_rfc3339(instant), "2026-06-13T10:00:00Z");
    }

    #[test]
    fn formatting_normalizes_non_utc_offsets() {
        let instant = time::OffsetDateTime::parse(
            "2026-06-13T12:00:00+02:00",
            &time::format_description::well_known::Rfc3339,
        )
        .expect("offset timestamp parses");
        assert_eq!(format_rfc3339(instant), "2026-06-13T10:00:00Z");
    }

    #[test]
    fn parses_legacy_numeric_offset() {
        let parsed = parse_rfc3339("2026-06-13T10:00:00+00:00").expect("legacy row parses");
        assert_eq!(parsed, datetime!(2026-06-13 10:00:00 UTC));
    }

    #[test]
    fn millisecond_timestamp_matches_epoch_math() {
        let instant = datetime!(2026-06-13 10:00:00.123 UTC);
        assert_eq!(unix_timestamp_millis(instant), 1_781_344_800_123);
    }
}
