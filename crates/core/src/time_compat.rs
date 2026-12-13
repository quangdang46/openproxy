//! The workspace's single chrono seam (migration step 1, see
//! `docs/dependency-audit.md`, RUSTSEC-2026-0543).
//!
//! Chrono is unmaintained (warning only, no vulnerability), and every
//! replacement evaluated so far diverges observably at some call site
//! (representable range beyond ±9999, `%Z` zone naming, RFC 3339
//! leniency / leap-second handling). Until the owner picks the target
//! semantics, all chrono use is confined to this module: every other
//! crate calls the plain-typed helpers below, so the eventual swap
//! (jiff, or an internal timezone module built on `tz_posix`) touches
//! this file plus its tests, not eleven call sites in four crates.
//!
//! Each helper is a verbatim delegation to the chrono expression it
//! replaced — same inputs, same fallbacks — and the tests at the
//! bottom pin that equivalence against direct chrono calls, including
//! edge instants (pre-epoch, leap dates, the 9999/10000 boundary,
//! out-of-range) and RFC 3339 edge forms (offset conversion,
//! fractional truncation, leap second, missing seconds). Local-zone
//! helpers read the host zone exactly as chrono's `Local` did; run
//! the tests under several `TZ` values to exercise DST/LMT offsets.

use chrono::{Datelike, Timelike};

/// A UTC instant. Opaque so chrono's `DateTime<Utc>` is no longer
/// part of any public API surface (it was `SigningTime::Utc`'s
/// payload); the inner value is preserved exactly, including
/// sub-millisecond precision from RFC 3339 parsing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UtcInstant(chrono::DateTime<chrono::Utc>);

impl UtcInstant {
    /// The Unix epoch (1970-01-01T00:00:00Z).
    pub fn epoch() -> Self {
        Self(chrono::DateTime::<chrono::Utc>::UNIX_EPOCH)
    }

    /// Instant at `ms` epoch milliseconds; `None` outside the
    /// representable range.
    pub fn from_epoch_millis(ms: i64) -> Option<Self> {
        chrono::DateTime::from_timestamp_millis(ms).map(Self)
    }

    /// Parse an RFC 3339 timestamp (any offset) into UTC; `None`
    /// when unparseable. Leniency is chrono's, unchanged: seconds
    /// are required, and a leap second (`:60`) is retained (it
    /// formats back as `:60`, pinned in the tests).
    pub fn parse_rfc3339(s: &str) -> Option<Self> {
        chrono::DateTime::parse_from_rfc3339(s)
            .ok()
            .map(|dt| Self(dt.with_timezone(&chrono::Utc)))
    }

    /// Format in UTC with a chrono format string (callers pass
    /// literals only, e.g. SigV4's `%Y%m%dT%H%M%SZ`).
    pub fn format_utc(&self, fmt: &str) -> String {
        self.0.format(fmt).to_string()
    }
}

/// Host-local wall-clock fields for an instant, for V8
/// `Date.prototype.toString` rendering.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalParts {
    /// Weekday, 0 = Sunday .. 6 = Saturday.
    pub weekday_from_sunday: u32,
    /// Month, 1..=12.
    pub month: u32,
    /// Day of month, 1..=31.
    pub day: u32,
    /// Proleptic Gregorian year (may exceed ±9999).
    pub year: i32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
    /// Host UTC offset in seconds at this instant.
    pub offset_seconds: i32,
    /// `%Z` zone name. On Linux this is the numeric offset
    /// (e.g. `-05:00`, `+07:06:30` for pre-1900 LMT), not an
    /// abbreviation — pinned by the tests below, and the reason a
    /// jiff swap would change output on non-UTC hosts.
    pub zone_name: String,
}

/// Local parts for `epoch_ms`; `None` outside the representable
/// range (callers fall back to UTC rendering, as before).
pub fn local_parts(epoch_ms: i64) -> Option<LocalParts> {
    let local = chrono::DateTime::from_timestamp_millis(epoch_ms)?.with_timezone(&chrono::Local);
    Some(LocalParts {
        weekday_from_sunday: local.weekday().num_days_from_sunday(),
        month: local.month(),
        day: local.day(),
        year: local.year(),
        hour: local.hour(),
        minute: local.minute(),
        second: local.second(),
        offset_seconds: local.offset().local_minus_utc(),
        zone_name: local.format("%Z").to_string(),
    })
}

/// UTC offset in seconds for the host zone at `utc_ms` (JS
/// `Date.parse` host-local semantics; the two-pass DST iteration is
/// the caller's). Fractional milliseconds truncate toward zero;
/// instants outside the representable range yield 0 — both exactly
/// as the four copied helpers this replaces behaved.
pub fn local_offset_seconds(utc_ms: f64) -> i32 {
    let Some(dt) = chrono::DateTime::from_timestamp_millis(utc_ms.trunc() as i64) else {
        return 0;
    };
    dt.with_timezone(&chrono::Local).offset().local_minus_utc()
}

/// Host-local wall time now as `(hour, minute, second)`.
pub fn local_now_hms() -> (u32, u32, u32) {
    let now = chrono::Local::now();
    (now.hour(), now.minute(), now.second())
}

/// Host-local wall time now as `HH:MM:SS` (log lines).
pub fn local_now_hms_string() -> String {
    chrono::Local::now().format("%H:%M:%S").to_string()
}

/// UTC now as RFC 3339 with milliseconds and `Z`
/// (`2026-12-13T14:55:56.789Z`).
pub fn utc_now_rfc3339_millis() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// `ms` epoch milliseconds as RFC 3339 with milliseconds and `Z`;
/// `None` outside the representable range. Years beyond 9999 render
/// signed (`+10000-01-01T00:00:00.000Z`), as before.
pub fn rfc3339_millis_from_epoch_ms(ms: i64) -> Option<String> {
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|d| d.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
}

/// Revive an RFC 3339 string (any offset) to the UTC ISO form
/// `YYYY-MM-DDTHH:MM:SS.fffZ`; `None` when unparseable. Fractional
/// seconds truncate to milliseconds (`%.3f`), as before.
pub fn parse_rfc3339_utc_iso_millis(s: &str) -> Option<String> {
    chrono::DateTime::parse_from_rfc3339(s).ok().map(|dt| {
        dt.with_timezone(&chrono::Utc)
            .format("%Y-%m-%dT%H:%M:%S%.3fZ")
            .to_string()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Instants spanning the behaviours callers depend on: epoch,
    /// pre-epoch, a leap day, pre-1900 (LMT offsets), DST-transition
    /// weekends, and the 9999/10000 boundary JS dates cross.
    const EDGE_MS: &[i64] = &[
        0,
        -1,
        1,
        -86_400_000,          // 1969-12-31T00:00:00Z
        951_782_400_000,      // 2000-02-29T00:00:00Z (leap day)
        -2_208_988_800_000,   // 1900-01-01T00:00:00Z (LMT era)
        -62_167_219_200_000,  // 0000-01-01T00:00:00Z
        1_772_956_800_000,    // 2026-03-08T08:00:00Z (US spring-forward)
        1_793_600_400_000,    // 2026-11-01T05:00:00Z (US fall-back)
        253_402_300_799_999,  // 9999-12-31T23:59:59.999Z
        253_402_300_800_000,  // +10000-01-01T00:00:00.000Z
        -377_705_116_800_000, // -10000-01-01T00:00:00.000Z
        i64::MAX,             // out of range
        i64::MIN,             // out of range
    ];

    #[test]
    fn local_offset_matches_direct_chrono() {
        for &ms in EDGE_MS {
            // The exact expression the four copied helpers used.
            let expected = chrono::DateTime::from_timestamp_millis(ms).map_or(0, |dt| {
                dt.with_timezone(&chrono::Local).offset().local_minus_utc()
            });
            assert_eq!(local_offset_seconds(ms as f64), expected, "ms={ms}");
            // Fractional ms truncate toward zero before conversion.
            assert_eq!(
                local_offset_seconds(ms as f64 + 0.9),
                expected,
                "ms={ms}+0.9"
            );
        }
        // Out-of-range magnitudes saturate the f64->i64 cast, then
        // fall back to 0, as before.
        assert_eq!(local_offset_seconds(1e30), 0);
        assert_eq!(local_offset_seconds(-1e30), 0);
        assert_eq!(local_offset_seconds(f64::INFINITY), 0);
        assert_eq!(local_offset_seconds(f64::NEG_INFINITY), 0);
    }

    #[test]
    fn local_parts_match_direct_chrono() {
        for &ms in EDGE_MS {
            let expected = chrono::DateTime::from_timestamp_millis(ms).map(|dt| {
                let local = dt.with_timezone(&chrono::Local);
                LocalParts {
                    weekday_from_sunday: local.weekday().num_days_from_sunday(),
                    month: local.month(),
                    day: local.day(),
                    year: local.year(),
                    hour: local.hour(),
                    minute: local.minute(),
                    second: local.second(),
                    offset_seconds: local.offset().local_minus_utc(),
                    zone_name: local.format("%Z").to_string(),
                }
            });
            assert_eq!(local_parts(ms), expected, "ms={ms}");
        }
        assert_eq!(local_parts(i64::MAX), None);
        assert_eq!(local_parts(i64::MIN), None);
    }

    #[test]
    fn rfc3339_millis_known_answers() {
        assert_eq!(
            rfc3339_millis_from_epoch_ms(0).as_deref(),
            Some("1970-01-01T00:00:00.000Z")
        );
        assert_eq!(
            rfc3339_millis_from_epoch_ms(-1).as_deref(),
            Some("1969-12-31T23:59:59.999Z")
        );
        assert_eq!(
            rfc3339_millis_from_epoch_ms(253_402_300_800_000).as_deref(),
            Some("+10000-01-01T00:00:00.000Z")
        );
        assert_eq!(rfc3339_millis_from_epoch_ms(i64::MAX), None);
        assert_eq!(rfc3339_millis_from_epoch_ms(i64::MIN), None);
    }

    #[test]
    fn parse_rfc3339_iso_millis_edges() {
        // Offset conversion to UTC.
        assert_eq!(
            parse_rfc3339_utc_iso_millis("2015-08-30T12:36:00Z").as_deref(),
            Some("2015-08-30T12:36:00.000Z")
        );
        assert_eq!(
            parse_rfc3339_utc_iso_millis("2015-08-30T19:36:00+07:00").as_deref(),
            Some("2015-08-30T12:36:00.000Z")
        );
        assert_eq!(
            parse_rfc3339_utc_iso_millis("2015-08-30T07:36:00-05:00").as_deref(),
            Some("2015-08-30T12:36:00.000Z")
        );
        // Fractional seconds truncate to millis, never round.
        assert_eq!(
            parse_rfc3339_utc_iso_millis("2015-08-30T12:36:00.123456789Z").as_deref(),
            Some("2015-08-30T12:36:00.123Z")
        );
        assert_eq!(
            parse_rfc3339_utc_iso_millis("2015-08-30T12:36:00.9999Z").as_deref(),
            Some("2015-08-30T12:36:00.999Z")
        );
        // Leap second is retained and formats back as :60 (chrono
        // semantics; jiff would clamp to :59 — a documented
        // divergence, and this refines the audit's earlier
        // "rolls to next minute" probe note, which held for
        // timestamp conversion, not this format path).
        assert_eq!(
            parse_rfc3339_utc_iso_millis("2015-06-30T23:59:60Z").as_deref(),
            Some("2015-06-30T23:59:60.000Z")
        );
        // Seconds are required (jiff would accept this — documented
        // divergence), and invalid dates/times reject.
        assert_eq!(parse_rfc3339_utc_iso_millis("2015-08-30T12:36Z"), None);
        assert_eq!(parse_rfc3339_utc_iso_millis("2015-02-30T12:36:00Z"), None);
        assert_eq!(parse_rfc3339_utc_iso_millis("2015-08-30T25:36:00Z"), None);
        assert_eq!(parse_rfc3339_utc_iso_millis("Invalid"), None);
        assert_eq!(parse_rfc3339_utc_iso_millis(""), None);
    }

    #[test]
    fn utc_instant_parse_and_format() {
        let dt = UtcInstant::parse_rfc3339("2015-08-30T12:36:00Z").unwrap();
        assert_eq!(dt.format_utc("%Y%m%dT%H%M%SZ"), "20150830T123600Z");
        // Same instant via offset spelling is equal.
        assert_eq!(
            UtcInstant::parse_rfc3339("2015-08-30T19:36:00+07:00"),
            Some(dt)
        );
        assert_eq!(UtcInstant::parse_rfc3339("2015-08-30T12:36Z"), None);
        assert_eq!(
            UtcInstant::epoch().format_utc("%Y%m%dT%H%M%SZ"),
            "19700101T000000Z"
        );
        assert_eq!(UtcInstant::from_epoch_millis(0), Some(UtcInstant::epoch()));
        assert_eq!(UtcInstant::from_epoch_millis(i64::MAX), None);
        // Sub-millisecond precision survives parsing (not truncated
        // to epoch millis): distinct instants stay distinct.
        assert_ne!(
            UtcInstant::parse_rfc3339("2015-08-30T12:36:00.000000001Z"),
            UtcInstant::parse_rfc3339("2015-08-30T12:36:00Z")
        );
    }

    #[test]
    fn now_helpers_shape() {
        let (h, m, s) = local_now_hms();
        assert!(h < 24 && m < 60 && s < 60);
        let hms = local_now_hms_string();
        assert_eq!(hms.len(), 8);
        assert_eq!(&hms[2..3], ":");
        assert_eq!(&hms[5..6], ":");
        let now = utc_now_rfc3339_millis();
        assert_eq!(now.len(), 24, "{now}");
        assert!(now.ends_with('Z'), "{now}");
        // Round-trips through the parser.
        assert_eq!(
            parse_rfc3339_utc_iso_millis(&now).as_deref(),
            Some(now.as_str())
        );
    }
}
