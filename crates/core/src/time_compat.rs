//! The workspace's single date/time seam (chrono migration final
//! step, see `docs/dependency-audit.md`, RUSTSEC-2026-0543).
//!
//! Step 1 confined every chrono call site to this module. Step 2
//! replaced the implementation behind the same plain-typed facade
//! with internal code, preserving chrono 0.4.45's observable
//! semantics exactly where the facade exposes them:
//!
//! - Civil conversion over chrono's full representable range
//!   (epoch-ms `-8334601228800000..=8210266876799999`, i.e.
//!   `-262143-01-01T00:00:00.000Z..=+262142-12-31T23:59:59.999Z`),
//!   including signed years beyond ±9999 in RFC 3339 output.
//! - RFC 3339 parsing with chrono's leniency and strictness:
//!   4-digit years `0000..=9999` only, `T`/`t`/space separator,
//!   seconds required, leap second `:60` retained (it formats back
//!   as `:60` and is not equal to the next minute), fractional
//!   seconds truncated past nanoseconds, `Z`/`z` or `±HH:MM`
//!   offsets with `HH <= 23`.
//! - `format_utc` for the specifier set documented on the method
//!   (the only format string callers pass is SigV4's
//!   `%Y%m%dT%H%M%SZ`); unsupported specifiers panic, as an invalid
//!   chrono format string did.
//! - Host-local zone resolution on Unix replicating chrono's
//!   `Local`: `TZ` handling (empty = UTC, `localtime` =
//!   `/etc/localtime`, `:path`/absolute/zoneinfo-relative TZif
//!   files, otherwise a strict POSIX TZ rule with no RFC 8536
//!   extensions), TZif v1/v2/v3 parsing (v4 rejected, footer
//!   extensions only on v3, leap-second records, pre-first-
//!   transition type = first type, extra-rule consistency
//!   validation), the `iana-time-zone` name fallback, then UTC,
//!   with chrono's thread-local 1-second recheck cache. An offset
//!   outside ±23:59:59 (only reachable via a crafted TZif file)
//!   panics with `No such local time`, as chrono did.
//! - `%Z` zone naming as the numeric offset (`-05:00`,
//!   `+07:06:30` for pre-1900 LMT), matching chrono's `Local`.
//!
//! Chrono is gone entirely: no dependency, dev-dependency, or
//! lockfile entry. The Windows path replicates chrono's `Local`
//! directly over kernel32 `GetTimeZoneInformationForYear` (the
//! same API chrono called) with the transition arithmetic in
//! pure, unit-tested code below; the single FFI call is the
//! crate's only `unsafe` block, scoped to `windows_ffi` under a
//! crate-level `deny(unsafe_code)`. The former chrono-oracle
//! tests are frozen known-answer vectors generated from chrono
//! 0.4.45 before its removal. Non-Unix non-Windows targets get
//! UTC local time.

use std::fmt::Write as _;

/// Smallest epoch-ms chrono's `DateTime::from_timestamp_millis`
/// accepts (`-262143-01-01T00:00:00.000Z`).
const MIN_EPOCH_MS: i64 = -8_334_601_228_800_000;
/// Largest epoch-ms chrono's `DateTime::from_timestamp_millis`
/// accepts (`+262142-12-31T23:59:59.999Z`).
const MAX_EPOCH_MS: i64 = 8_210_266_876_799_999;

// ---------------------------------------------------------------------
// Civil calendar math (proleptic Gregorian, Howard Hinnant's
// days-from-civil algorithms; exact for the full i64 day range used
// here, including negative years).
// ---------------------------------------------------------------------

fn days_from_civil(year: i64, month: u32, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = if month > 2 { month - 3 } else { month + 9 } as i64;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

/// Weekday of an epoch day, 0 = Sunday (1970-01-01 was Thursday).
fn weekday_from_sunday(days: i64) -> u32 {
    (days + 4).rem_euclid(7) as u32
}

struct Civil {
    year: i64,
    month: u32,
    day: u32,
    hour: u32,
    minute: u32,
    second: u32,
    days: i64,
}

fn civil_from_secs(secs: i64) -> Civil {
    let days = secs.div_euclid(86_400);
    let tod = secs.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    Civil {
        year,
        month,
        day,
        hour: (tod / 3600) as u32,
        minute: ((tod % 3600) / 60) as u32,
        second: (tod % 60) as u32,
        days,
    }
}

/// Chrono's `%Y` / RFC 3339 year rendering: zero-padded 4 digits
/// for `0..=9999`, signed outside that range (`+10000`, `-0001`).
fn format_year(year: i64) -> String {
    if (0..=9999).contains(&year) {
        format!("{year:04}")
    } else if year > 9999 {
        format!("+{year}")
    } else {
        format!("-{:04}", -year)
    }
}

/// Chrono's numeric-offset `%Z` rendering for a `FixedOffset`:
/// `±HH:MM`, with `:SS` appended when the offset has a seconds
/// component.
fn zone_name_for_offset(offset_seconds: i32) -> String {
    let sign = if offset_seconds < 0 { '-' } else { '+' };
    let abs = offset_seconds.unsigned_abs();
    let (h, m, s) = (abs / 3600, (abs % 3600) / 60, abs % 60);
    if s == 0 {
        format!("{sign}{h:02}:{m:02}")
    } else {
        format!("{sign}{h:02}:{m:02}:{s:02}")
    }
}

// ---------------------------------------------------------------------
// UtcInstant
// ---------------------------------------------------------------------

/// A UTC instant. Opaque so no date/time library type is part of
/// any public API surface (it was `SigningTime::Utc`'s payload).
/// Stored as epoch seconds plus nanoseconds; `nanos` may reach
/// `2_000_000_000` for a retained leap second, exactly as chrono
/// represented it (`23:59:60.5` = second 59 with 1.5s of nanos),
/// so leap instants stay distinct from the next minute and format
/// back as `:60`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UtcInstant {
    secs: i64,
    nanos: u32,
}

impl UtcInstant {
    /// The Unix epoch (1970-01-01T00:00:00Z).
    pub fn epoch() -> Self {
        Self { secs: 0, nanos: 0 }
    }

    /// Instant at `ms` epoch milliseconds; `None` outside the
    /// representable range (see module docs).
    pub fn from_epoch_millis(ms: i64) -> Option<Self> {
        if !(MIN_EPOCH_MS..=MAX_EPOCH_MS).contains(&ms) {
            return None;
        }
        Some(Self {
            secs: ms.div_euclid(1000),
            nanos: (ms.rem_euclid(1000) * 1_000_000) as u32,
        })
    }

    /// Parse an RFC 3339 timestamp (any offset) into UTC; `None`
    /// when unparseable. Leniency is chrono's, unchanged: 4-digit
    /// years only, seconds required, a leap second (`:60`) is
    /// retained (it formats back as `:60`, pinned in the tests).
    pub fn parse_rfc3339(s: &str) -> Option<Self> {
        parse_rfc3339(s)
    }

    /// Format in UTC. Supported specifiers: `%Y %y %m %d %e %H %k
    /// %I %l %M %S %f %.f %.3f %.6f %.9f %3f %6f %9f %P %p %j %u
    /// %w %a %A %b %B %h %F %T %R %r %D %v %s %z %:z %::z %:::z %Z
    /// %% %n %t`, with `-`/`_`/`0` padding modifiers on the numeric
    /// fields. Anything else panics, as an invalid chrono format
    /// string did. Callers pass literals only (SigV4's
    /// `%Y%m%dT%H%M%SZ`).
    pub fn format_utc(&self, fmt: &str) -> String {
        format_instant(self.secs, self.nanos, fmt)
    }
}

fn parse_rfc3339(s: &str) -> Option<UtcInstant> {
    let b = s.as_bytes();
    let mut at = 0usize;
    let digits = |at: &mut usize, n: usize| -> Option<i64> {
        let slice = b.get(*at..*at + n)?;
        if !slice.iter().all(u8::is_ascii_digit) {
            return None;
        }
        *at += n;
        Some(slice.iter().fold(0i64, |v, c| v * 10 + (c - b'0') as i64))
    };
    let eat = |at: &mut usize, c: u8| -> Option<()> {
        if b.get(*at) == Some(&c) {
            *at += 1;
            Some(())
        } else {
            None
        }
    };

    let year = digits(&mut at, 4)?;
    eat(&mut at, b'-')?;
    let month = digits(&mut at, 2)? as u32;
    eat(&mut at, b'-')?;
    let day = digits(&mut at, 2)? as u32;
    match b.get(at) {
        Some(b'T' | b't' | b' ') => at += 1,
        _ => return None,
    }
    let hour = digits(&mut at, 2)?;
    eat(&mut at, b':')?;
    let minute = digits(&mut at, 2)?;
    eat(&mut at, b':')?;
    let second = digits(&mut at, 2)?;

    let mut nanos: u32 = 0;
    if b.get(at) == Some(&b'.') {
        at += 1;
        let start = at;
        let mut scale = 100_000_000u32;
        while let Some(c) = b.get(at) {
            if !c.is_ascii_digit() {
                break;
            }
            if scale > 0 {
                nanos += (c - b'0') as u32 * scale;
                scale /= 10;
            }
            at += 1;
        }
        if at == start {
            return None;
        }
    }

    let offset_secs: i64 = match b.get(at) {
        Some(b'Z' | b'z') => {
            at += 1;
            0
        }
        Some(sign @ (b'+' | b'-')) => {
            let sign = if *sign == b'-' { -1 } else { 1 };
            at += 1;
            let oh = digits(&mut at, 2)?;
            eat(&mut at, b':')?;
            let om = digits(&mut at, 2)?;
            if oh > 23 || om > 59 {
                return None;
            }
            sign * (oh * 3600 + om * 60)
        }
        _ => return None,
    };
    if at != b.len() {
        return None;
    }
    if !(1..=12).contains(&month)
        || day < 1
        || day > days_in_month(year, month)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }
    let leap = second == 60;
    let local_secs = days_from_civil(year, month, day as i64) * 86_400
        + hour * 3600
        + minute * 60
        + if leap { 59 } else { second };
    Some(UtcInstant {
        secs: local_secs - offset_secs,
        nanos: nanos + if leap { 1_000_000_000 } else { 0 },
    })
}

const WEEKDAY_SHORT: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const WEEKDAY_LONG: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];
const MONTH_SHORT: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];
const MONTH_LONG: [&str; 12] = [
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

fn format_instant(secs: i64, nanos: u32, fmt: &str) -> String {
    let civil = civil_from_secs(secs);
    let second = civil.second + nanos / 1_000_000_000;
    let subsec_nanos = nanos % 1_000_000_000;
    let weekday = weekday_from_sunday(civil.days) as usize;
    let hour12 = match civil.hour % 12 {
        0 => 12,
        h => h,
    };

    // Numeric field with chrono padding: default zero-pad to
    // `width` (space-pad when `space_default`), `-` = no pad,
    // `_` = space-pad, `0` = zero-pad.
    fn num(out: &mut String, value: u32, width: usize, modifier: Option<u8>, space_default: bool) {
        let text = value.to_string();
        let pad = match modifier {
            Some(b'-') => None,
            Some(b'_') => Some(' '),
            Some(b'0') => Some('0'),
            _ if space_default => Some(' '),
            _ => Some('0'),
        };
        if let Some(pad) = pad {
            for _ in text.len()..width {
                out.push(pad);
            }
        }
        out.push_str(&text);
    }

    let bytes = fmt.as_bytes();
    let mut out = String::with_capacity(fmt.len() + 16);
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] != b'%' {
            // Copy one UTF-8 char verbatim.
            let ch_len = fmt[i..].chars().next().map_or(1, char::len_utf8);
            out.push_str(&fmt[i..i + ch_len]);
            i += ch_len;
            continue;
        }
        i += 1;
        let mut modifier = None;
        if matches!(bytes.get(i), Some(b'-' | b'_' | b'0')) {
            modifier = bytes.get(i).copied();
            i += 1;
        }
        // `%.f` / `%.3f` style fractional-second precision.
        let mut dot_precision: Option<Option<usize>> = None;
        if bytes.get(i) == Some(&b'.') {
            i += 1;
            let start = i;
            let mut precision = 0usize;
            while let Some(c) = bytes.get(i) {
                if !c.is_ascii_digit() {
                    break;
                }
                precision = precision * 10 + (c - b'0') as usize;
                i += 1;
            }
            dot_precision = Some(if i > start { Some(precision) } else { None });
        }
        // `%3f` style width, and `%:`/`%::`/`%:::` offset forms.
        let mut width: Option<usize> = None;
        if modifier.is_none()
            && dot_precision.is_none()
            && let Some(c) = bytes.get(i)
            && c.is_ascii_digit()
        {
            width = Some((c - b'0') as usize);
            i += 1;
        }
        let mut colons = 0usize;
        while bytes.get(i) == Some(&b':') {
            colons += 1;
            i += 1;
        }
        let spec = match bytes.get(i) {
            Some(c) => *c,
            None => panic!("unsupported format specifier at end of {fmt:?}"),
        };
        i += 1;
        match (spec, dot_precision, width, colons) {
            (b'%', None, None, 0) => out.push('%'),
            (b'n', None, None, 0) => out.push('\n'),
            (b't', None, None, 0) => out.push('\t'),
            (b'Y', None, None, 0) => out.push_str(&format_year(civil.year)),
            (b'y', None, None, 0) => num(
                &mut out,
                civil.year.rem_euclid(100) as u32,
                2,
                modifier,
                false,
            ),
            (b'm', None, None, 0) => num(&mut out, civil.month, 2, modifier, false),
            (b'd', None, None, 0) => num(&mut out, civil.day, 2, modifier, false),
            (b'e', None, None, 0) => num(&mut out, civil.day, 2, modifier, true),
            (b'H', None, None, 0) => num(&mut out, civil.hour, 2, modifier, false),
            (b'k', None, None, 0) => num(&mut out, civil.hour, 2, modifier, true),
            (b'I', None, None, 0) => num(&mut out, hour12, 2, modifier, false),
            (b'l', None, None, 0) => num(&mut out, hour12, 2, modifier, true),
            (b'M', None, None, 0) => num(&mut out, civil.minute, 2, modifier, false),
            (b'S', None, None, 0) => num(&mut out, second, 2, modifier, false),
            (b'P', None, None, 0) => out.push_str(if civil.hour < 12 { "am" } else { "pm" }),
            (b'p', None, None, 0) => out.push_str(if civil.hour < 12 { "AM" } else { "PM" }),
            (b'j', None, None, 0) => {
                let ordinal = (civil.days - days_from_civil(civil.year, 1, 1) + 1) as u32;
                num(&mut out, ordinal, 3, modifier, false);
            }
            (b'u', None, None, 0) => num(
                &mut out,
                if weekday == 0 { 7 } else { weekday as u32 },
                1,
                modifier,
                false,
            ),
            (b'w', None, None, 0) => num(&mut out, weekday as u32, 1, modifier, false),
            (b'a', None, None, 0) => out.push_str(WEEKDAY_SHORT[weekday]),
            (b'A', None, None, 0) => out.push_str(WEEKDAY_LONG[weekday]),
            (b'b' | b'h', None, None, 0) => out.push_str(MONTH_SHORT[(civil.month - 1) as usize]),
            (b'B', None, None, 0) => out.push_str(MONTH_LONG[(civil.month - 1) as usize]),
            (b'F', None, None, 0) => {
                let _ = write!(
                    out,
                    "{}-{:02}-{:02}",
                    format_year(civil.year),
                    civil.month,
                    civil.day
                );
            }
            (b'T', None, None, 0) => {
                let _ = write!(out, "{:02}:{:02}:{:02}", civil.hour, civil.minute, second);
            }
            (b'R', None, None, 0) => {
                let _ = write!(out, "{:02}:{:02}", civil.hour, civil.minute);
            }
            (b'r', None, None, 0) => {
                let _ = write!(
                    out,
                    "{:02}:{:02}:{:02} {}",
                    hour12,
                    civil.minute,
                    second,
                    if civil.hour < 12 { "AM" } else { "PM" }
                );
            }
            (b'D', None, None, 0) => {
                let _ = write!(
                    out,
                    "{:02}/{:02}/{:02}",
                    civil.month,
                    civil.day,
                    civil.year.rem_euclid(100)
                );
            }
            (b'v', None, None, 0) => {
                let _ = write!(
                    out,
                    "{:2}-{}-{}",
                    civil.day,
                    MONTH_SHORT[(civil.month - 1) as usize],
                    format_year(civil.year)
                );
            }
            (b's', None, None, 0) => {
                let _ = write!(out, "{secs}");
            }
            (b'f', None, width, 0) => {
                let digits = format!("{subsec_nanos:09}");
                let take = width.unwrap_or(9).min(9);
                out.push_str(&digits[..take]);
            }
            (b'f', Some(precision), None, 0) => {
                let digits = format!("{subsec_nanos:09}");
                match precision {
                    Some(p) => {
                        out.push('.');
                        out.push_str(&digits[..p.min(9)]);
                        for _ in 9..p {
                            out.push('0');
                        }
                    }
                    None => {
                        // Chrono `%.f`: dot plus 3/6/9 digits,
                        // omitted entirely at zero.
                        if subsec_nanos != 0 {
                            let take = if subsec_nanos.is_multiple_of(1_000_000) {
                                3
                            } else if subsec_nanos.is_multiple_of(1_000) {
                                6
                            } else {
                                9
                            };
                            out.push('.');
                            out.push_str(&digits[..take]);
                        }
                    }
                }
            }
            (b'z', None, None, 0) => out.push_str("+0000"),
            (b'z', None, None, 1) => out.push_str("+00:00"),
            (b'z', None, None, 2) => out.push_str("+00:00:00"),
            (b'z', None, None, 3) => out.push_str("+00"),
            (b'Z', None, None, 0) => out.push_str("UTC"),
            _ => panic!("unsupported format specifier %{} in {fmt:?}", spec as char),
        }
    }
    out
}

// ---------------------------------------------------------------------
// Facade helpers
// ---------------------------------------------------------------------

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
    /// `%Z` zone name: the numeric offset (e.g. `-05:00`,
    /// `+07:06:30` for pre-1900 LMT), not an abbreviation — pinned
    /// by the tests below, and the reason a jiff swap would change
    /// output on non-UTC hosts.
    pub zone_name: String,
}

/// Local parts for `epoch_ms`; `None` outside the representable
/// range (callers fall back to UTC rendering, as before).
pub fn local_parts(epoch_ms: i64) -> Option<LocalParts> {
    if !(MIN_EPOCH_MS..=MAX_EPOCH_MS).contains(&epoch_ms) {
        return None;
    }
    let secs = epoch_ms.div_euclid(1000);
    let offset_seconds = host_offset_at(secs);
    let civil = civil_from_secs(secs + offset_seconds as i64);
    Some(LocalParts {
        weekday_from_sunday: weekday_from_sunday(civil.days),
        month: civil.month,
        day: civil.day,
        year: civil.year as i32,
        hour: civil.hour,
        minute: civil.minute,
        second: civil.second,
        offset_seconds,
        zone_name: zone_name_for_offset(offset_seconds),
    })
}

/// UTC offset in seconds for the host zone at `utc_ms` (JS
/// `Date.parse` host-local semantics; the two-pass DST iteration is
/// the caller's). Fractional milliseconds truncate toward zero;
/// instants outside the representable range yield 0 — both exactly
/// as the four copied helpers this replaces behaved.
pub fn local_offset_seconds(utc_ms: f64) -> i32 {
    let ms = utc_ms.trunc() as i64;
    if !(MIN_EPOCH_MS..=MAX_EPOCH_MS).contains(&ms) {
        return 0;
    }
    host_offset_at(ms.div_euclid(1000))
}

fn now_epoch_ms() -> i64 {
    match std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
        Ok(d) => (d.as_secs() as i64) * 1000 + d.subsec_millis() as i64,
        Err(e) => {
            let d = e.duration();
            -((d.as_secs() as i64) * 1000) - (d.subsec_millis() as i64)
        }
    }
}

/// Host-local wall time now as `(hour, minute, second)`.
pub fn local_now_hms() -> (u32, u32, u32) {
    let secs = now_epoch_ms().div_euclid(1000);
    let civil = civil_from_secs(secs + host_offset_at(secs) as i64);
    (civil.hour, civil.minute, civil.second)
}

/// Host-local wall time now as `HH:MM:SS` (log lines).
pub fn local_now_hms_string() -> String {
    let (h, m, s) = local_now_hms();
    format!("{h:02}:{m:02}:{s:02}")
}

/// UTC now as RFC 3339 with milliseconds and `Z`
/// (`2026-12-13T14:55:56.789Z`).
pub fn utc_now_rfc3339_millis() -> String {
    rfc3339_millis_from_epoch_ms(now_epoch_ms()).unwrap_or_default()
}

/// `ms` epoch milliseconds as RFC 3339 with milliseconds and `Z`;
/// `None` outside the representable range. Years beyond 9999 render
/// signed (`+10000-01-01T00:00:00.000Z`), as before.
pub fn rfc3339_millis_from_epoch_ms(ms: i64) -> Option<String> {
    if !(MIN_EPOCH_MS..=MAX_EPOCH_MS).contains(&ms) {
        return None;
    }
    let civil = civil_from_secs(ms.div_euclid(1000));
    Some(format!(
        "{}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        format_year(civil.year),
        civil.month,
        civil.day,
        civil.hour,
        civil.minute,
        civil.second,
        ms.rem_euclid(1000)
    ))
}

/// Revive an RFC 3339 string (any offset) to the UTC ISO form
/// `YYYY-MM-DDTHH:MM:SS.fffZ`; `None` when unparseable. Fractional
/// seconds truncate to milliseconds, as before.
pub fn parse_rfc3339_utc_iso_millis(s: &str) -> Option<String> {
    let instant = parse_rfc3339(s)?;
    let civil = civil_from_secs(instant.secs);
    Some(format!(
        "{}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        format_year(civil.year),
        civil.month,
        civil.day,
        civil.hour,
        civil.minute,
        civil.second + instant.nanos / 1_000_000_000,
        (instant.nanos % 1_000_000_000) / 1_000_000
    ))
}

// ---------------------------------------------------------------------
// Host-local offset
// ---------------------------------------------------------------------

/// Host UTC offset in seconds at `unix_secs`. Panics with
/// `No such local time` when the zone's offset is outside
/// ±23:59:59, matching chrono's `with_timezone(&Local)`.
#[cfg(unix)]
fn host_offset_at(unix_secs: i64) -> i32 {
    unix_zone::host_offset_at(unix_secs)
}

/// Windows: replicate chrono 0.4.45's `Local` exactly. It asked
/// kernel32 `GetTimeZoneInformationForYear` for the rules of the
/// UTC instant's year (clamped to the API's 1601..=30827 range
/// for the query, but transitions resolved in the unclamped
/// year) and computed the offset from the standard/daylight
/// biases and transition rules itself; any failure (API error,
/// out-of-range bias, invalid transition fields) surfaced as
/// `MappedLocalTime::None`, which `with_timezone(&Local)`
/// panicked on with `No such local time`. Same here.
#[cfg(windows)]
fn host_offset_at(unix_secs: i64) -> i32 {
    let year = civil_from_secs(unix_secs).year;
    let tz =
        windows_ffi::tz_info_for_year(windows_zone::ref_year(year)).expect("No such local time");
    windows_zone::offset_at(unix_secs, &tz).expect("No such local time")
}

/// Pure Windows zone arithmetic (chrono's `offset_from_utc_datetime`
/// over `TIME_ZONE_INFORMATION` fields), compiled under `test` on
/// every platform so the known-answer tests below pin it without
/// a Windows host. Only the kernel32 query itself is FFI.
#[cfg(any(windows, test))]
mod windows_zone {
    use super::{civil_from_secs, days_from_civil, days_in_month, weekday_from_sunday};

    /// `SYSTEMTIME` fields as returned inside
    /// `TIME_ZONE_INFORMATION`. In a transition rule `year == 0`
    /// and `day` is the nth weekday (1..=5, 5 = last) of `month`;
    /// a nonzero `year` is a concrete date; `year == 0 &&
    /// month == 0` means no transition.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub(super) struct SystemTimeFields {
        pub year: u16,
        pub month: u16,
        pub day_of_week: u16,
        pub day: u16,
        pub hour: u16,
        pub minute: u16,
        pub second: u16,
        pub milliseconds: u16,
    }

    /// The `TIME_ZONE_INFORMATION` fields chrono read. Biases are
    /// minutes to add to local time to get UTC (Win32 convention,
    /// sign-flipped versus a UTC offset).
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub(super) struct TzInfoFields {
        pub bias: i32,
        pub standard_date: SystemTimeFields,
        pub standard_bias: i32,
        pub daylight_date: SystemTimeFields,
        pub daylight_bias: i32,
    }

    /// Year to pass to `GetTimeZoneInformationForYear`: chrono
    /// clamped the instant's year to the API's 1601..=30827 range
    /// for the query only.
    pub(super) fn ref_year(year: i64) -> u16 {
        year.clamp(1601, 30827) as u16
    }

    /// `FixedOffset::west_opt(bias_minutes * 60)`: the offset is
    /// the negated bias, valid only strictly inside ±24h.
    fn offset_from_bias_minutes(bias_minutes: i32) -> Option<i32> {
        let secs = bias_minutes.checked_mul(60)?;
        (-86_399..=86_399).contains(&secs).then_some(-secs)
    }

    /// Resolve a transition `SYSTEMTIME` to an epoch instant
    /// `(secs, nanos)` in local wall time. Outer `None` = invalid
    /// fields (chrono's `Err`), inner `None` = no transition.
    /// Time validation is chrono's `NaiveTime::from_hms_milli_opt`
    /// exactly: `second == 60` is invalid, but milliseconds up to
    /// 1999 are accepted at `second == 59` (its leap-second
    /// representation, retained here as nanos past 1s so ordering
    /// matches chrono's).
    fn transition_local(st: &SystemTimeFields, year: i64) -> Option<Option<(i64, u32)>> {
        if st.year == 0 && st.month == 0 {
            return Some(None);
        }
        if st.hour > 23
            || st.minute > 59
            || st.second > 59
            || st.milliseconds >= 2000
            || (st.milliseconds >= 1000 && st.second != 59)
        {
            return None;
        }
        let (year, month, day) = if st.year != 0 {
            // Concrete date, used as-is whatever year the instant
            // is in (chrono did the same).
            let (y, m, d) = (st.year as i64, st.month as u32, st.day as u32);
            if !(1..=12).contains(&m) || d < 1 || d > days_in_month(y, m) {
                return None;
            }
            (y, m, d)
        } else {
            // Rule: nth `day_of_week` (0 = Sunday) of `month` in
            // the instant's (unclamped) year; a missing 5th
            // occurrence falls back to the 4th.
            let month = st.month as u32;
            if !(1..=12).contains(&month) || st.day_of_week > 6 || !(1..=5).contains(&st.day) {
                return None;
            }
            let first_weekday = weekday_from_sunday(days_from_civil(year, month, 1));
            let delta = (st.day_of_week as u32 + 7 - first_weekday) % 7;
            let mut day = 1 + delta + (st.day as u32 - 1) * 7;
            if day > days_in_month(year, month) {
                if st.day != 5 {
                    return None;
                }
                day -= 7;
            }
            (year, month, day)
        };
        let secs = days_from_civil(year, month, day as i64) * 86_400
            + st.hour as i64 * 3600
            + st.minute as i64 * 60
            + st.second as i64;
        let nanos = st.milliseconds as u32 * 1_000_000;
        Some(Some((secs, nanos)))
    }

    /// Host UTC offset in seconds at `unix_secs` under these
    /// rules; `None` exactly where chrono's Windows `Local`
    /// returned `MappedLocalTime::None`. Both biases are
    /// validated even when there is no DST transition, as chrono
    /// computed both offsets unconditionally. Transition
    /// instants are converted to UTC with the offset in effect
    /// before the transition (standard date is given in daylight
    /// time, daylight date in standard time).
    pub(super) fn offset_at(unix_secs: i64, tz: &TzInfoFields) -> Option<i32> {
        let year = civil_from_secs(unix_secs).year;
        let std_offset = offset_from_bias_minutes(tz.bias.checked_add(tz.standard_bias)?)?;
        let dst_offset = offset_from_bias_minutes(tz.bias.checked_add(tz.daylight_bias)?)?;
        let std_transition = transition_local(&tz.standard_date, year)?;
        let dst_transition = transition_local(&tz.daylight_date, year)?;
        let utc = (unix_secs, 0u32);
        let to_utc = |local: (i64, u32), offset: i32| (local.0 - offset as i64, local.1);
        Some(match (std_transition, dst_transition) {
            (Some(std_t), Some(dst_t)) => {
                let std_utc = to_utc(std_t, dst_offset);
                let dst_utc = to_utc(dst_t, std_offset);
                if dst_utc < std_utc {
                    // Northern hemisphere: DST between the two.
                    if utc >= dst_utc && utc < std_utc {
                        dst_offset
                    } else {
                        std_offset
                    }
                } else {
                    // Southern hemisphere: standard between the two.
                    if utc >= std_utc && utc < dst_utc {
                        std_offset
                    } else {
                        dst_offset
                    }
                }
            }
            (Some(std_t), None) => {
                if utc < to_utc(std_t, dst_offset) {
                    dst_offset
                } else {
                    std_offset
                }
            }
            (None, Some(dst_t)) => {
                if utc < to_utc(dst_t, std_offset) {
                    std_offset
                } else {
                    dst_offset
                }
            }
            (None, None) => std_offset,
        })
    }
}

/// The crate's only `unsafe` code: one kernel32 query, the same
/// call chrono's Windows `Local` made (via `windows-link`; here
/// declared directly, so no new dependency). Scoped `allow`
/// under the crate-level `deny(unsafe_code)` in `lib.rs`.
#[cfg(windows)]
#[allow(unsafe_code)]
mod windows_ffi {
    use super::windows_zone::{SystemTimeFields, TzInfoFields};

    /// Win32 `SYSTEMTIME` (8 `WORD`s).
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct SystemTime {
        year: u16,
        month: u16,
        day_of_week: u16,
        day: u16,
        hour: u16,
        minute: u16,
        second: u16,
        milliseconds: u16,
    }

    /// Win32 `TIME_ZONE_INFORMATION`.
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct TimeZoneInformation {
        bias: i32,
        standard_name: [u16; 32],
        standard_date: SystemTime,
        standard_bias: i32,
        daylight_name: [u16; 32],
        daylight_date: SystemTime,
        daylight_bias: i32,
    }

    const _: () = assert!(core::mem::size_of::<SystemTime>() == 16);
    const _: () = assert!(core::mem::size_of::<TimeZoneInformation>() == 172);
    const _: () = assert!(core::mem::align_of::<TimeZoneInformation>() == 4);

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetTimeZoneInformationForYear(
            year: u16,
            dynamic_time_zone_information: *const core::ffi::c_void,
            time_zone_information: *mut TimeZoneInformation,
        ) -> i32;
    }

    fn fields(st: SystemTime) -> SystemTimeFields {
        SystemTimeFields {
            year: st.year,
            month: st.month,
            day_of_week: st.day_of_week,
            day: st.day,
            hour: st.hour,
            minute: st.minute,
            second: st.second,
            milliseconds: st.milliseconds,
        }
    }

    /// Rules for `year` (already clamped to 1601..=30827) in the
    /// host zone; `None` when the API fails, as chrono treated a
    /// zero return.
    pub(super) fn tz_info_for_year(year: u16) -> Option<TzInfoFields> {
        let mut tz = TimeZoneInformation::default();
        // SAFETY: `tz` is a valid, writable
        // `TIME_ZONE_INFORMATION` with the Win32 layout asserted
        // above; a null dynamic-zone pointer selects the host
        // zone per the API contract; `year` is in the documented
        // 1601..=30827 range. The call writes only through the
        // out-pointer and retains no pointers.
        let ok = unsafe { GetTimeZoneInformationForYear(year, core::ptr::null(), &mut tz) };
        (ok != 0).then(|| TzInfoFields {
            bias: tz.bias,
            standard_date: fields(tz.standard_date),
            standard_bias: tz.standard_bias,
            daylight_date: fields(tz.daylight_date),
            daylight_bias: tz.daylight_bias,
        })
    }
}

#[cfg(all(not(unix), not(windows)))]
fn host_offset_at(_unix_secs: i64) -> i32 {
    0
}

// ---------------------------------------------------------------------
// Unix host zone: TZif + POSIX rule evaluation replicating chrono
// 0.4.45's `Local` (itself a pure-Rust TZif reader, not libc).
// ---------------------------------------------------------------------

#[cfg(unix)]
mod unix_zone {
    use super::{civil_from_days, days_from_civil, is_leap_year};
    use std::cell::RefCell;
    use std::collections::hash_map;
    use std::hash::Hasher;
    use std::io::Read as _;
    use std::path::{Path, PathBuf};
    use std::time::SystemTime;

    #[derive(Clone, Debug, PartialEq, Eq)]
    struct LocalType {
        offset: i32,
        is_dst: bool,
        /// Validated zone abbreviation (3..=7 chars of
        /// alphanumerics/`+`/`-`), kept only for the extra-rule
        /// consistency check; `%Z` rendering uses the offset.
        name: Option<Vec<u8>>,
    }

    impl LocalType {
        fn new(offset: i32, is_dst: bool, name: Option<&[u8]>) -> Option<Self> {
            if offset == i32::MIN {
                return None;
            }
            let name = match name {
                Some(name) => {
                    if !(3..=7).contains(&name.len())
                        || !name
                            .iter()
                            .all(|b| b.is_ascii_alphanumeric() || *b == b'+' || *b == b'-')
                    {
                        return None;
                    }
                    Some(name.to_vec())
                }
                None => None,
            };
            Some(Self {
                offset,
                is_dst,
                name,
            })
        }

        fn utc() -> Self {
            Self {
                offset: 0,
                is_dst: false,
                name: None,
            }
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum RuleDay {
        /// `Jn`: 1..=365, Feb 29 never counted.
        Julian1(u16),
        /// `n`: 0..=365, leap day counted.
        Julian0(u16),
        MonthWeekday {
            month: u8,
            week: u8,
            weekday: u8,
        },
    }

    impl RuleDay {
        /// `(month, day_of_month)` for `year`; day may overflow the
        /// month (Julian0 365 in a non-leap year = Dec 32), which
        /// `days_from_civil` absorbs, as chrono's arithmetic did.
        fn transition_date(&self, year: i64) -> (u32, i64) {
            const CUMUL: [i64; 12] = [0, 31, 59, 90, 120, 151, 181, 212, 243, 273, 304, 334];
            const DAYS_IN_MONTH: [i64; 12] = [31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
            match *self {
                RuleDay::Julian1(n) => {
                    let n = n as i64;
                    let month = match CUMUL.binary_search(&(n - 1)) {
                        Ok(x) => x + 1,
                        Err(x) => x,
                    };
                    (month as u32, n - CUMUL[month - 1])
                }
                RuleDay::Julian0(n) => {
                    let leap = is_leap_year(year) as i64;
                    let cumul = [
                        0,
                        31,
                        59 + leap,
                        90 + leap,
                        120 + leap,
                        151 + leap,
                        181 + leap,
                        212 + leap,
                        243 + leap,
                        273 + leap,
                        304 + leap,
                        334 + leap,
                    ];
                    let n = n as i64;
                    let month = match cumul.binary_search(&n) {
                        Ok(x) => x + 1,
                        Err(x) => x,
                    };
                    (month as u32, 1 + n - cumul[month - 1])
                }
                RuleDay::MonthWeekday {
                    month,
                    week,
                    weekday,
                } => {
                    let leap = is_leap_year(year) as i64;
                    let mut days_in_month = DAYS_IN_MONTH[(month - 1) as usize];
                    if month == 2 {
                        days_in_month += leap;
                    }
                    let first_weekday = (4 + days_from_civil(year, month as u32, 1)).rem_euclid(7);
                    let first_occurrence = 1 + (weekday as i64 - first_weekday).rem_euclid(7);
                    let mut day = first_occurrence + (week as i64 - 1) * 7;
                    if day > days_in_month {
                        day -= 7;
                    }
                    (month as u32, day)
                }
            }
        }

        fn unix_time(&self, year: i64, day_time_in_utc: i64) -> i64 {
            let (month, day) = self.transition_date(year);
            days_from_civil(year, month, day) * 86_400 + day_time_in_utc
        }
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    enum Rule {
        Fixed(LocalType),
        Alternate {
            std: LocalType,
            dst: LocalType,
            start: RuleDay,
            start_time: i32,
            end: RuleDay,
            end_time: i32,
        },
    }

    impl Rule {
        /// Local type in effect at `unix_secs`; `None` only when
        /// the year is outside chrono's i32-guarded range (not
        /// reachable from facade inputs, reachable from a crafted
        /// TZif last-transition during validation).
        fn find(&self, unix_secs: i64) -> Option<&LocalType> {
            match self {
                Rule::Fixed(t) => Some(t),
                Rule::Alternate {
                    std,
                    dst,
                    start,
                    start_time,
                    end,
                    end_time,
                } => {
                    let start_utc = *start_time as i64 - std.offset as i64;
                    let end_utc = *end_time as i64 - dst.offset as i64;
                    let year = civil_from_days(unix_secs.div_euclid(86_400)).0;
                    if !(i32::MIN as i64 + 2..=i32::MAX as i64 - 2).contains(&year) {
                        return None;
                    }
                    // Chrono's AlternateTime::find_local_time_type,
                    // including its previous/next-year probes for
                    // transition times outside [0h, 24h].
                    let cur_start = start.unix_time(year, start_utc);
                    let cur_end = end.unix_time(year, end_utc);
                    let is_dst = if cur_start <= cur_end {
                        if unix_secs < cur_start {
                            if unix_secs < end.unix_time(year - 1, end_utc) {
                                start.unix_time(year - 1, start_utc) <= unix_secs
                            } else {
                                false
                            }
                        } else if unix_secs < cur_end {
                            true
                        } else if start.unix_time(year + 1, start_utc) <= unix_secs {
                            unix_secs < end.unix_time(year + 1, end_utc)
                        } else {
                            false
                        }
                    } else if unix_secs < cur_end {
                        if unix_secs < start.unix_time(year - 1, start_utc) {
                            unix_secs < end.unix_time(year - 1, end_utc)
                        } else {
                            true
                        }
                    } else if unix_secs < cur_start {
                        false
                    } else if end.unix_time(year + 1, end_utc) <= unix_secs {
                        start.unix_time(year + 1, start_utc) <= unix_secs
                    } else {
                        true
                    };
                    Some(if is_dst { dst } else { std })
                }
            }
        }
    }

    #[derive(Clone, Debug)]
    pub(super) struct Zone {
        /// `(unix_leap_time, type_index)`, strictly increasing.
        transitions: Vec<(i64, usize)>,
        types: Vec<LocalType>,
        /// `(unix_leap_time, correction)`.
        leaps: Vec<(i64, i32)>,
        extra: Option<Rule>,
    }

    impl Zone {
        fn utc() -> Self {
            Self {
                transitions: Vec::new(),
                types: vec![LocalType::utc()],
                leaps: Vec::new(),
                extra: None,
            }
        }

        fn unix_to_leap(&self, unix_secs: i64) -> Option<i64> {
            let mut leap_time = unix_secs;
            for &(at, correction) in &self.leaps {
                if leap_time < at {
                    break;
                }
                leap_time = unix_secs.checked_add(correction as i64)?;
            }
            Some(leap_time)
        }

        fn leap_to_unix(&self, leap_time: i64) -> Option<i64> {
            if leap_time == i64::MIN {
                return None;
            }
            let index = match self.leaps.binary_search_by_key(&(leap_time - 1), |l| l.0) {
                Ok(x) => x + 1,
                Err(x) => x,
            };
            let correction = if index > 0 {
                self.leaps[index - 1].1
            } else {
                0
            };
            leap_time.checked_sub(correction as i64)
        }

        fn find_type(&self, unix_secs: i64) -> Option<&LocalType> {
            let extra = match self.transitions.last() {
                None => match &self.extra {
                    Some(rule) => rule,
                    None => return Some(&self.types[0]),
                },
                Some(last) => {
                    let leap_time = self.unix_to_leap(unix_secs)?;
                    if leap_time >= last.0 {
                        match &self.extra {
                            Some(rule) => rule,
                            None => return Some(&self.types[last.1]),
                        }
                    } else {
                        let index = match self.transitions.binary_search_by_key(&leap_time, |t| t.0)
                        {
                            Ok(x) => x + 1,
                            Err(x) => x,
                        };
                        let type_index = if index > 0 {
                            self.transitions[index - 1].1
                        } else {
                            0
                        };
                        return Some(&self.types[type_index]);
                    }
                }
            };
            extra.find(unix_secs)
        }

        fn validate(self) -> Option<Self> {
            if self.types.is_empty() {
                return None;
            }
            for (i, transition) in self.transitions.iter().enumerate() {
                if transition.1 >= self.types.len() {
                    return None;
                }
                if i + 1 < self.transitions.len() && transition.0 >= self.transitions[i + 1].0 {
                    return None;
                }
            }
            if !self.leaps.is_empty()
                && !(self.leaps[0].0 >= 0 && self.leaps[0].1.saturating_abs() == 1)
            {
                return None;
            }
            for pair in self.leaps.windows(2) {
                let diff_time = pair[1].0.saturating_sub(pair[0].0);
                let diff_correction = pair[1].1.saturating_sub(pair[0].1).saturating_abs();
                if !(diff_time >= 86_400 * 28 - 1 && diff_correction == 1) {
                    return None;
                }
            }
            if let (Some(rule), Some(last)) = (&self.extra, self.transitions.last()) {
                let last_type = &self.types[last.1];
                let unix_secs = self.leap_to_unix(last.0)?;
                let rule_type = rule.find(unix_secs)?;
                if last_type.offset != rule_type.offset
                    || last_type.is_dst != rule_type.is_dst
                    || last_type.name != rule_type.name
                {
                    return None;
                }
            }
            Some(self)
        }
    }

    // --- POSIX TZ rule parsing (chrono's strictness) ---

    struct Cursor<'a> {
        bytes: &'a [u8],
        at: usize,
    }

    impl<'a> Cursor<'a> {
        fn peek(&self) -> Option<u8> {
            self.bytes.get(self.at).copied()
        }
        fn is_empty(&self) -> bool {
            self.at >= self.bytes.len()
        }
        fn read_while(&mut self, f: impl Fn(u8) -> bool) -> &'a [u8] {
            let start = self.at;
            while self.peek().is_some_and(&f) {
                self.at += 1;
            }
            &self.bytes[start..self.at]
        }
        fn read_int(&mut self) -> Option<i64> {
            let digits = self.read_while(|b| b.is_ascii_digit());
            if digits.is_empty() {
                return None;
            }
            digits.iter().try_fold(0i64, |v, c| {
                v.checked_mul(10)?.checked_add((c - b'0') as i64)
            })
        }
        fn eat(&mut self, c: u8) -> bool {
            if self.peek() == Some(c) {
                self.at += 1;
                true
            } else {
                false
            }
        }
    }

    fn parse_name<'a>(cursor: &mut Cursor<'a>) -> Option<&'a [u8]> {
        if cursor.peek() != Some(b'<') {
            return Some(cursor.read_while(|b| b.is_ascii_alphabetic()));
        }
        cursor.at += 1;
        let name = cursor.read_while(|b| b != b'>');
        if !cursor.eat(b'>') {
            return None;
        }
        Some(name)
    }

    fn parse_hhmmss(cursor: &mut Cursor) -> Option<(i64, i64, i64)> {
        let hour = cursor.read_int()?;
        let (mut minute, mut second) = (0, 0);
        if cursor.eat(b':') {
            minute = cursor.read_int()?;
            if cursor.eat(b':') {
                second = cursor.read_int()?;
            }
        }
        Some((hour, minute, second))
    }

    fn parse_signed_hhmmss(cursor: &mut Cursor) -> Option<(i64, i64, i64, i64)> {
        let sign = match cursor.peek() {
            Some(b'+') => {
                cursor.at += 1;
                1
            }
            Some(b'-') => {
                cursor.at += 1;
                -1
            }
            _ => 1,
        };
        let (hour, minute, second) = parse_hhmmss(cursor)?;
        Some((sign, hour, minute, second))
    }

    /// POSIX offset (added to local time to get UTC), bounded to
    /// ±23:59:59 as chrono required.
    fn parse_offset(cursor: &mut Cursor) -> Option<i32> {
        let (sign, hour, minute, second) = parse_signed_hhmmss(cursor)?;
        if hour > 23 || minute > 59 || second > 59 {
            return None;
        }
        Some((sign * (hour * 3600 + minute * 60 + second)) as i32)
    }

    fn parse_rule_day(cursor: &mut Cursor, extensions: bool) -> Option<(RuleDay, i32)> {
        let day = match cursor.peek() {
            Some(b'M') => {
                cursor.at += 1;
                let month = cursor.read_int()?;
                if !cursor.eat(b'.') {
                    return None;
                }
                let week = cursor.read_int()?;
                if !cursor.eat(b'.') {
                    return None;
                }
                let weekday = cursor.read_int()?;
                if !(1..=12).contains(&month)
                    || !(1..=5).contains(&week)
                    || !(0..=6).contains(&weekday)
                {
                    return None;
                }
                RuleDay::MonthWeekday {
                    month: month as u8,
                    week: week as u8,
                    weekday: weekday as u8,
                }
            }
            Some(b'J') => {
                cursor.at += 1;
                let n = cursor.read_int()?;
                if !(1..=365).contains(&n) {
                    return None;
                }
                RuleDay::Julian1(n as u16)
            }
            _ => {
                let n = cursor.read_int()?;
                if !(0..=365).contains(&n) {
                    return None;
                }
                RuleDay::Julian0(n as u16)
            }
        };
        let time = if cursor.eat(b'/') {
            if extensions {
                let (sign, hour, minute, second) = parse_signed_hhmmss(cursor)?;
                if hour > 167 || minute > 59 || second > 59 {
                    return None;
                }
                (sign * (hour * 3600 + minute * 60 + second)) as i32
            } else {
                let (hour, minute, second) = parse_hhmmss(cursor)?;
                if hour > 24 || minute > 59 || second > 59 {
                    return None;
                }
                (hour * 3600 + minute * 60 + second) as i32
            }
        } else {
            2 * 3600
        };
        Some((day, time))
    }

    /// Parse a POSIX TZ string. `extensions` allows RFC 8536
    /// signed/>24h transition times (TZif v3 footers only, as
    /// chrono allowed); `s`/`u`/`g`/`z` suffixes are rejected in
    /// both modes, as chrono rejected them. A DST name without
    /// rules is rejected, as chrono rejected it.
    fn parse_tz_string(bytes: &[u8], extensions: bool) -> Option<Rule> {
        let mut cursor = Cursor { bytes, at: 0 };
        let std_name = parse_name(&mut cursor)?;
        let std_offset = parse_offset(&mut cursor)?;
        if cursor.is_empty() {
            return Some(Rule::Fixed(LocalType::new(
                -std_offset,
                false,
                Some(std_name),
            )?));
        }
        let dst_name = parse_name(&mut cursor)?;
        let dst_offset = match cursor.peek() {
            Some(b',') => std_offset - 3600,
            Some(_) => parse_offset(&mut cursor)?,
            None => return None,
        };
        if cursor.is_empty() || !cursor.eat(b',') {
            return None;
        }
        let (start, start_time) = parse_rule_day(&mut cursor, extensions)?;
        if !cursor.eat(b',') {
            return None;
        }
        let (end, end_time) = parse_rule_day(&mut cursor, extensions)?;
        if !cursor.is_empty() {
            return None;
        }
        if start_time.unsigned_abs() >= 604_800 || end_time.unsigned_abs() >= 604_800 {
            return None;
        }
        Some(Rule::Alternate {
            std: LocalType::new(-std_offset, false, Some(std_name))?,
            dst: LocalType::new(-dst_offset, true, Some(dst_name))?,
            start,
            start_time,
            end,
            end_time,
        })
    }

    fn zone_from_rule(rule: Rule) -> Option<Zone> {
        let types = match &rule {
            Rule::Fixed(t) => vec![t.clone()],
            Rule::Alternate { std, dst, .. } => vec![std.clone(), dst.clone()],
        };
        Zone {
            transitions: Vec::new(),
            types,
            leaps: Vec::new(),
            extra: Some(rule),
        }
        .validate()
    }

    // --- TZif parsing (chrono's strictness) ---

    struct TzifBlock<'a> {
        version: u8,
        transition_times: &'a [u8],
        transition_types: &'a [u8],
        local_time_types: &'a [u8],
        names: &'a [u8],
        leap_seconds: &'a [u8],
        std_walls: &'a [u8],
        ut_locals: &'a [u8],
        time_size: usize,
        type_count: usize,
        char_count: usize,
    }

    fn read_block<'a>(bytes: &'a [u8], at: &mut usize, first: bool) -> Option<TzifBlock<'a>> {
        let take = |at: &mut usize, n: usize| -> Option<&'a [u8]> {
            let slice = bytes.get(*at..at.checked_add(n)?)?;
            *at += n;
            Some(slice)
        };
        if take(at, 4)? != b"TZif" {
            return None;
        }
        let version = take(at, 1)?[0];
        if !matches!(version, 0 | b'2' | b'3') {
            return None;
        }
        take(at, 15)?;
        let count = |at: &mut usize| -> Option<usize> {
            Some(u32::from_be_bytes(take(at, 4)?.try_into().ok()?) as usize)
        };
        let ut_local_count = count(at)?;
        let std_wall_count = count(at)?;
        let leap_count = count(at)?;
        let transition_count = count(at)?;
        let type_count = count(at)?;
        let char_count = count(at)?;
        if type_count == 0
            || char_count == 0
            || !(ut_local_count == 0 || ut_local_count == type_count)
            || !(std_wall_count == 0 || std_wall_count == type_count)
        {
            return None;
        }
        let time_size = if first { 4 } else { 8 };
        Some(TzifBlock {
            version,
            transition_times: take(at, transition_count.checked_mul(time_size)?)?,
            transition_types: take(at, transition_count)?,
            local_time_types: take(at, type_count.checked_mul(6)?)?,
            names: take(at, char_count)?,
            leap_seconds: take(at, leap_count.checked_mul(time_size + 4)?)?,
            std_walls: take(at, std_wall_count)?,
            ut_locals: take(at, ut_local_count)?,
            time_size,
            type_count,
            char_count,
        })
    }

    fn parse_tzif(bytes: &[u8]) -> Option<Zone> {
        let mut at = 0usize;
        let first = read_block(bytes, &mut at, true)?;
        let (block, footer) = if first.version == 0 {
            if at != bytes.len() {
                return None;
            }
            (first, None)
        } else {
            let second = read_block(bytes, &mut at, false)?;
            (second, Some(&bytes[at..]))
        };
        let parse_time = |arr: &[u8]| -> i64 {
            if block.version == 0 {
                i32::from_be_bytes(arr[..4].try_into().expect("4-byte slice")) as i64
            } else {
                i64::from_be_bytes(arr[..8].try_into().expect("8-byte slice"))
            }
        };
        let transitions = block
            .transition_times
            .chunks_exact(block.time_size)
            .zip(block.transition_types)
            .map(|(time, &index)| (parse_time(time), index as usize))
            .collect::<Vec<_>>();
        let mut types = Vec::with_capacity(block.type_count);
        for arr in block.local_time_types.as_chunks::<6>().0 {
            let offset = i32::from_be_bytes(arr[..4].try_into().expect("4-byte slice"));
            let is_dst = match arr[4] {
                0 => false,
                1 => true,
                _ => return None,
            };
            let char_index = arr[5] as usize;
            if char_index >= block.char_count {
                return None;
            }
            let name_bytes = &block.names[char_index..];
            let position = name_bytes.iter().position(|&c| c == 0)?;
            let name = &name_bytes[..position];
            types.push(LocalType::new(
                offset,
                is_dst,
                if name.is_empty() { None } else { Some(name) },
            )?);
        }
        let leaps = block
            .leap_seconds
            .chunks_exact(block.time_size + 4)
            .map(|arr| {
                (
                    parse_time(&arr[..block.time_size]),
                    i32::from_be_bytes(
                        arr[block.time_size..block.time_size + 4]
                            .try_into()
                            .expect("4-byte slice"),
                    ),
                )
            })
            .collect::<Vec<_>>();
        for i in 0..block.type_count {
            let std_wall = block.std_walls.get(i).copied().unwrap_or(0);
            let ut_local = block.ut_locals.get(i).copied().unwrap_or(0);
            if (std_wall, ut_local) == (0, 1) {
                return None;
            }
        }
        let extra = match footer {
            None => None,
            Some(footer) => {
                let footer = std::str::from_utf8(footer).ok()?;
                if !(footer.starts_with('\n') && footer.ends_with('\n')) {
                    return None;
                }
                let tz_string = footer.trim_matches(|c: char| c.is_ascii_whitespace());
                if tz_string.starts_with(':') || tz_string.contains('\0') {
                    return None;
                }
                if tz_string.is_empty() {
                    None
                } else {
                    Some(parse_tz_string(
                        tz_string.as_bytes(),
                        block.version == b'3',
                    )?)
                }
            }
        };
        Zone {
            transitions,
            types,
            leaps,
            extra,
        }
        .validate()
    }

    // --- Zone resolution (chrono's `Local` on Unix) ---

    const ZONE_INFO_DIRECTORIES: [&str; 4] = [
        "/usr/share/zoneinfo",
        "/share/zoneinfo",
        "/etc/zoneinfo",
        "/usr/share/lib/zoneinfo",
    ];

    #[cfg(target_os = "aix")]
    const TZDB_LOCATION: &str = "/usr/share/lib/zoneinfo";
    #[cfg(not(target_os = "aix"))]
    const TZDB_LOCATION: &str = "/usr/share/zoneinfo";

    /// Open the TZif file for `path` (absolute, or relative to the
    /// zoneinfo directories) and read it. Outer `None` = no file
    /// could be opened; inner `None` = opened but unreadable.
    /// Chrono stopped at the first file it could open, so an
    /// unreadable/invalid first match does not fall through to
    /// later directories or to POSIX-rule parsing.
    fn find_tz_file(path: &str) -> Option<Option<Vec<u8>>> {
        let path = Path::new(path);
        let mut file = if path.is_absolute() {
            std::fs::File::open(path).ok()?
        } else {
            let mut opened = None;
            for folder in ZONE_INFO_DIRECTORIES {
                if let Ok(file) = std::fs::File::open(PathBuf::from(folder).join(path)) {
                    opened = Some(file);
                    break;
                }
            }
            opened?
        };
        let mut bytes = Vec::new();
        Some(file.read_to_end(&mut bytes).ok().map(|_| bytes))
    }

    /// Zone named by the `TZ` value, or `None` to fall back.
    /// Mirrors chrono: empty = UTC, `localtime` = `/etc/localtime`,
    /// `:path` = TZif file only, otherwise TZif file if one opens,
    /// else a strict POSIX rule over the ASCII-trimmed string.
    fn zone_from_env(env_tz: Option<&str>) -> Option<Zone> {
        let tz = env_tz.unwrap_or("localtime");
        if tz.is_empty() {
            return Some(Zone::utc());
        }
        if tz == "localtime" {
            return parse_tzif(&std::fs::read("/etc/localtime").ok()?);
        }
        if let Some(rest) = tz.strip_prefix(':') {
            return parse_tzif(&find_tz_file(rest)??);
        }
        if let Some(opened) = find_tz_file(tz) {
            return parse_tzif(&opened?);
        }
        let trimmed = tz.trim_matches(|c: char| c.is_ascii_whitespace());
        zone_from_rule(parse_tz_string(trimmed.as_bytes(), false)?)
    }

    fn fallback_zone() -> Option<Zone> {
        let name = iana_time_zone::get_timezone().ok()?;
        parse_tzif(&std::fs::read(format!("{TZDB_LOCATION}/{name}")).ok()?)
    }

    fn current_zone(env_tz: Option<&str>) -> Zone {
        zone_from_env(env_tz)
            .or_else(fallback_zone)
            .unwrap_or_else(Zone::utc)
    }

    // Thread-local cache with chrono's policy: reuse for under a
    // second, then re-resolve only when the `TZ` value hash or
    // `/etc/localtime` mtime changed.
    enum Source {
        LocalTime { mtime: SystemTime },
        Environment { hash: u64 },
    }

    impl Source {
        fn new(env_tz: Option<&str>) -> Source {
            match env_tz {
                Some(tz) => {
                    let mut hasher = hash_map::DefaultHasher::new();
                    hasher.write(tz.as_bytes());
                    Source::Environment {
                        hash: hasher.finish(),
                    }
                }
                None => match std::fs::symlink_metadata("/etc/localtime") {
                    Ok(data) => Source::LocalTime {
                        mtime: data.modified().unwrap_or_else(|_| SystemTime::now()),
                    },
                    Err(_) => Source::LocalTime {
                        mtime: SystemTime::now(),
                    },
                },
            }
        }
    }

    struct Cache {
        zone: Zone,
        source: Source,
        last_checked: SystemTime,
    }

    thread_local! {
        static CACHE: RefCell<Option<Cache>> = const { RefCell::new(None) };
    }

    pub(super) fn host_offset_at(unix_secs: i64) -> i32 {
        CACHE.with(|cache| {
            let mut cache = cache.borrow_mut();
            let cache = cache.get_or_insert_with(|| {
                let env_tz = std::env::var("TZ").ok();
                Cache {
                    last_checked: SystemTime::now(),
                    source: Source::new(env_tz.as_deref()),
                    zone: current_zone(env_tz.as_deref()),
                }
            });
            let now = SystemTime::now();
            match now.duration_since(cache.last_checked) {
                Ok(d) if d.as_secs() < 1 => {}
                _ => {
                    let env_tz = std::env::var("TZ").ok();
                    let new_source = Source::new(env_tz.as_deref());
                    let out_of_date = match (&cache.source, &new_source) {
                        (Source::Environment { .. }, Source::LocalTime { .. })
                        | (Source::LocalTime { .. }, Source::Environment { .. }) => true,
                        (Source::LocalTime { mtime: old }, Source::LocalTime { mtime })
                            if old != mtime =>
                        {
                            true
                        }
                        (Source::Environment { hash: old }, Source::Environment { hash })
                            if old != hash =>
                        {
                            true
                        }
                        _ => false,
                    };
                    if out_of_date {
                        cache.zone = current_zone(env_tz.as_deref());
                    }
                    cache.last_checked = now;
                    cache.source = new_source;
                }
            }
            let offset = cache
                .zone
                .find_type(unix_secs)
                .expect("unable to select local time type")
                .offset;
            // Chrono converted through `FixedOffset::east_opt`,
            // which rejects ±24h and beyond; `with_timezone`
            // then panicked. Mirror that.
            if !(-86_399..=86_399).contains(&offset) {
                panic!("No such local time");
            }
            offset
        })
    }

    #[cfg(test)]
    pub(super) mod test_support {
        use super::*;

        pub fn zone_offset_at(zone: &Zone, unix_secs: i64) -> Option<i32> {
            zone.find_type(unix_secs).map(|t| t.offset)
        }
        pub fn parse_tzif_zone(bytes: &[u8]) -> Option<Zone> {
            parse_tzif(bytes)
        }
        pub fn parse_rule_zone(bytes: &[u8], extensions: bool) -> Option<Zone> {
            zone_from_rule(parse_tz_string(bytes, extensions)?)
        }
        pub fn zone_from_env_value(tz: Option<&str>) -> Option<Zone> {
            zone_from_env(tz)
        }
        pub type TestZone = Zone;
    }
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
        1_793_511_600_000,    // 2026-11-01T07:00:00Z (US fall-back)
        253_402_300_799_999,  // 9999-12-31T23:59:59.999Z
        253_402_300_800_000,  // +10000-01-01T00:00:00.000Z
        -377_705_116_800_000, // -9999-01-01T00:00:00.000Z
        MIN_EPOCH_MS,
        MAX_EPOCH_MS,
        MIN_EPOCH_MS - 1, // out of range
        MAX_EPOCH_MS + 1, // out of range
        i64::MAX,         // out of range
        i64::MIN,         // out of range
    ];

    /// Deterministic sample of epoch-ms across the full
    /// representable range (LCG; no rand dependency in tests).
    fn sampled_ms(count: usize) -> Vec<i64> {
        let mut state = 0x853c_49e6_748f_ea9bu64;
        let span = (MAX_EPOCH_MS as i128 - MIN_EPOCH_MS as i128 + 1) as u128;
        (0..count)
            .map(|_| {
                state = state
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                (MIN_EPOCH_MS as i128 + ((state as u128 * span) >> 64) as i128) as i64
            })
            .collect()
    }

    #[test]
    fn local_offset_invariants() {
        // Host-zone dependent, so no frozen offset table here:
        // the zone engines themselves are pinned by known answers
        // (unix TZif/POSIX tests below, windows_zone tests), and
        // this pins the facade wiring around them. Run under
        // several TZ values (UTC, America/New_York,
        // Asia/Ho_Chi_Minh, EST5EDT,M3.2.0,M11.1.0, invalid) for
        // DST/LMT/fallback coverage on Unix.
        let mut cases: Vec<i64> = EDGE_MS.to_vec();
        cases.extend(sampled_ms(2_000));
        // Hourly across both 2026 US DST transitions.
        for base in [1_772_956_800_000i64, 1_793_511_600_000] {
            for h in -72..72 {
                cases.push(base + h * 3_600_000);
            }
        }
        for ms in cases {
            let offset = local_offset_seconds(ms as f64);
            if (MIN_EPOCH_MS..=MAX_EPOCH_MS).contains(&ms) {
                assert!((-86_399..=86_399).contains(&offset), "ms={ms}");
                // Fractional milliseconds truncate toward zero
                // (below MAX_EPOCH_MS, where +0.9 stays in range).
                if ms < MAX_EPOCH_MS {
                    assert_eq!(local_offset_seconds(ms as f64 + 0.9), offset, "ms={ms}+0.9");
                }
                // Same offset the local-parts rendering uses.
                assert_eq!(
                    local_parts(ms).map(|parts| parts.offset_seconds),
                    Some(offset),
                    "ms={ms}"
                );
            } else {
                assert_eq!(offset, 0, "ms={ms}");
            }
        }
        assert_eq!(local_offset_seconds(1e30), 0);
        assert_eq!(local_offset_seconds(-1e30), 0);
        assert_eq!(local_offset_seconds(f64::INFINITY), 0);
        assert_eq!(local_offset_seconds(f64::NEG_INFINITY), 0);
        // NaN truncates/casts to 0ms, as it did through chrono.
        assert_eq!(local_offset_seconds(f64::NAN), local_offset_seconds(0.0));
    }

    #[test]
    fn local_parts_invariants() {
        let mut cases: Vec<i64> = EDGE_MS.to_vec();
        cases.extend(sampled_ms(2_000));
        for ms in cases {
            let parts = local_parts(ms);
            if !(MIN_EPOCH_MS..=MAX_EPOCH_MS).contains(&ms) {
                assert_eq!(parts, None, "ms={ms}");
                continue;
            }
            let parts = parts.expect("in-range ms has local parts");
            assert!(parts.weekday_from_sunday <= 6, "ms={ms}");
            assert!((1..=12).contains(&parts.month), "ms={ms}");
            assert!(
                parts.day >= 1 && parts.day <= days_in_month(parts.year as i64, parts.month),
                "ms={ms}"
            );
            assert!(
                parts.hour < 24 && parts.minute < 60 && parts.second < 60,
                "ms={ms}"
            );
            // Wall fields minus the offset reconstruct the instant.
            let days = days_from_civil(parts.year as i64, parts.month, parts.day as i64);
            assert_eq!(
                parts.weekday_from_sunday,
                weekday_from_sunday(days),
                "ms={ms}"
            );
            let wall_secs = days * 86_400
                + parts.hour as i64 * 3600
                + parts.minute as i64 * 60
                + parts.second as i64;
            assert_eq!(
                wall_secs - parts.offset_seconds as i64,
                ms.div_euclid(1000),
                "ms={ms}"
            );
            assert_eq!(parts.zone_name, zone_name_for_offset(parts.offset_seconds));
        }
    }

    #[test]
    fn zone_name_known_answers() {
        // Chrono `Local` `%Z` was the numeric offset, including a
        // seconds component for LMT-era offsets.
        for (offset, expected) in [
            (0, "+00:00"),
            (-18_000, "-05:00"),
            (19_800, "+05:30"),
            (20_700, "+05:45"),
            (25_590, "+07:06:30"),  // Asia/Ho_Chi_Minh LMT
            (-17_762, "-04:56:02"), // America/New_York LMT
            (86_399, "+23:59:59"),
            (-86_399, "-23:59:59"),
            (61, "+00:01:01"),
            (-61, "-00:01:01"),
        ] {
            assert_eq!(zone_name_for_offset(offset), expected, "offset={offset}");
        }
    }

    #[test]
    fn rfc3339_millis_known_answers() {
        // Frozen vectors generated from chrono 0.4.45
        // (`to_rfc3339_opts(SecondsFormat::Millis, true)`) before
        // its removal: EDGE_MS, every 25th of sampled_ms(5_000),
        // and a stride of the Feb-29/century-boundary cases.
        #[rustfmt::skip]
        let vectors: &[(i64, Option<&str>)] = &[
            (0, Some("1970-01-01T00:00:00.000Z")),
            (-1, Some("1969-12-31T23:59:59.999Z")),
            (1, Some("1970-01-01T00:00:00.001Z")),
            (-86400000, Some("1969-12-31T00:00:00.000Z")),
            (951782400000, Some("2000-02-29T00:00:00.000Z")),
            (-2208988800000, Some("1900-01-01T00:00:00.000Z")),
            (-62167219200000, Some("0000-01-01T00:00:00.000Z")),
            (1772956800000, Some("2026-03-08T08:00:00.000Z")),
            (1793511600000, Some("2026-11-01T05:40:00.000Z")),
            (253402300799999, Some("9999-12-31T23:59:59.999Z")),
            (253402300800000, Some("+10000-01-01T00:00:00.000Z")),
            (-377705116800000, Some("-9999-01-01T00:00:00.000Z")),
            (-8334601228800000, Some("-262143-01-01T00:00:00.000Z")),
            (8210266876799999, Some("+262142-12-31T23:59:59.999Z")),
            (-8334601228800001, None),
            (8210266876800000, None),
            (9223372036854775807, None),
            (-9223372036854775808, None),
            (-8207530260342974, Some("-258117-09-20T19:14:17.026Z")),
            (5588607822011206, Some("+179065-12-06T21:40:11.206Z")),
            (5884146478649286, Some("+188431-03-07T04:57:29.286Z")),
            (-4026058494232913, Some("-125611-04-14T18:16:07.087Z")),
            (-5392285884255553, Some("-168905-04-06T17:55:44.447Z")),
            (8200796349115467, Some("+261842-11-22T09:51:55.467Z")),
            (-669465894729512, Some("-19245-06-22T03:27:50.488Z")),
            (3180598487564168, Some("+102759-02-26T11:52:44.168Z")),
            (-4802348527119360, Some("-150211-08-19T10:01:20.640Z")),
            (5379447442236488, Some("+172437-11-26T04:10:36.488Z")),
            (-6904073197281748, Some("-216812-08-18T09:38:38.252Z")),
            (-5098650976242732, Some("-159600-03-07T22:09:17.268Z")),
            (7842081546699854, Some("+250475-09-02T17:11:39.854Z")),
            (-4857037362260508, Some("-151944-08-11T18:55:39.492Z")),
            (-3271773887608991, Some("-101709-08-12T16:06:31.009Z")),
            (2240182865919362, Some("+72958-07-27T10:18:39.362Z")),
            (7926408846638556, Some("+253147-11-25T03:10:38.556Z")),
            (-3892451889082568, Some("-121377-02-10T12:08:37.432Z")),
            (7920659197114379, Some("+252965-09-12T06:18:34.379Z")),
            (-2023356253063313, Some("-62148-05-23T20:22:16.687Z")),
            (-4201721096897870, Some("-131178-10-04T18:51:42.130Z")),
            (2308592311121852, Some("+75126-05-19T09:58:41.852Z")),
            (5712558348152492, Some("+182993-10-07T11:22:32.492Z")),
            (-1474819883951517, Some("-44766-10-26T10:00:48.483Z")),
            (7455422104595915, Some("+238222-12-03T16:36:35.915Z")),
            (258989145563800, Some("+10177-01-14T13:19:23.800Z")),
            (7492451874634202, Some("+239396-05-06T23:50:34.202Z")),
            (-4879539374584143, Some("-152657-07-21T19:56:55.857Z")),
            (5175994803344001, Some("+165990-09-30T06:15:44.001Z")),
            (3730004416174605, Some("+120169-02-18T09:49:34.605Z")),
            (-7933283697462102, Some("-249426-03-31T20:02:17.898Z")),
            (5631215678928667, Some("+180416-02-14T09:28:48.667Z")),
            (-5544480965933584, Some("-173728-05-23T14:21:06.416Z")),
            (2695513885209894, Some("+87387-06-08T09:00:09.894Z")),
            (1456058804301426, Some("+48110-09-01T10:58:21.426Z")),
            (835114132215187, Some("+28433-09-17T19:50:15.187Z")),
            (454533142720308, Some("+16373-08-01T06:18:40.308Z")),
            (-7730564428632062, Some("-243002-03-01T16:02:47.938Z")),
            (7400422030810087, Some("+236480-01-14T18:20:10.087Z")),
            (1085859201008350, Some("+36379-07-05T19:50:08.350Z")),
            (-7163419883174079, Some("-225030-04-05T15:33:45.921Z")),
            (3686727524984925, Some("+118797-09-29T11:09:44.925Z")),
            (-3351963308408885, Some("-104250-07-06T08:59:51.115Z")),
            (-4283203576198453, Some("-133760-09-06T12:50:01.547Z")),
            (-3338684652276223, Some("-103829-04-18T12:35:23.777Z")),
            (-1548089721912482, Some("-47088-12-27T21:14:47.518Z")),
            (1128255505730483, Some("+37722-12-29T19:08:50.483Z")),
            (8137740279347667, Some("+259844-09-21T18:55:47.667Z")),
            (619924554246575, Some("+21614-08-17T17:04:06.575Z")),
            (-1793940551279023, Some("-54878-04-16T04:12:00.977Z")),
            (-4042545771212097, Some("-126134-10-28T19:06:27.903Z")),
            (2962898093243696, Some("+95860-07-03T00:07:23.696Z")),
            (1846880723638215, Some("+60495-04-27T07:13:58.215Z")),
            (2868398379241608, Some("+92865-12-04T07:34:01.608Z")),
            (3024237696332328, Some("+97804-04-12T02:45:32.328Z")),
            (7767896731302736, Some("+248124-11-06T04:01:42.736Z")),
            (-1451281238117109, Some("-44020-09-23T10:44:42.891Z")),
            (986107579937543, Some("+33218-07-04T04:12:17.543Z")),
            (-5536203397567942, Some("-173466-09-12T18:53:52.058Z")),
            (-1728692201065021, Some("-52811-12-04T09:55:34.979Z")),
            (-36207036732212, Some("0822-08-24T01:47:47.788Z")),
            (6679411484751685, Some("+213632-02-15T07:05:51.685Z")),
            (7326982501135338, Some("+234152-10-31T04:58:55.338Z")),
            (3752795330164458, Some("+120891-05-08T03:16:04.458Z")),
            (-3130037956684262, Some("-97217-01-17T20:01:55.738Z")),
            (5539276058174068, Some("+177502-09-03T09:56:14.068Z")),
            (7488222158010406, Some("+239262-04-24T22:33:30.406Z")),
            (473150231137013, Some("+16963-07-14T19:45:37.013Z")),
            (-5258392245737612, Some("-164662-03-08T15:17:42.388Z")),
            (6903481864002366, Some("+220732-08-19T11:06:42.366Z")),
            (372529395869591, Some("+13774-12-26T19:44:29.591Z")),
            (-7112282632387084, Some("-223410-09-25T23:26:52.916Z")),
            (1046252440747310, Some("+35124-06-03T05:59:07.310Z")),
            (4537943969417931, Some("+145771-09-20T15:30:17.931Z")),
            (-4083510895061048, Some("-127432-09-09T10:02:18.952Z")),
            (-2685351138000954, Some("-83126-08-11T00:19:59.046Z")),
            (-3394740148937008, Some("-105606-12-20T01:17:42.992Z")),
            (-1733956855993486, Some("-52977-02-04T21:46:46.514Z")),
            (4231224947952766, Some("+136052-03-06T23:19:12.766Z")),
            (-247424933137804, Some("-5871-06-01T11:54:22.196Z")),
            (-7167309621519337, Some("-225154-12-31T12:41:20.663Z")),
            (7759871699234831, Some("+247870-07-18T20:27:14.831Z")),
            (-1129138808457059, Some("-33811-01-05T18:59:02.941Z")),
            (825535417487700, Some("+28130-03-06T01:44:47.700Z")),
            (8025861585643478, Some("+256299-06-06T12:00:43.478Z")),
            (7367075614470499, Some("+235423-05-02T20:54:30.499Z")),
            (-5142719399757059, Some("-160997-09-17T17:24:02.941Z")),
            (7094635528345760, Some("+226790-01-19T03:12:25.760Z")),
            (5191254721350079, Some("+166474-04-24T16:22:30.079Z")),
            (-1826539063128727, Some("-55911-04-12T14:01:11.273Z")),
            (-3671449723213726, Some("-114374-05-22T22:39:46.274Z")),
            (1973358579671361, Some("+64503-03-31T09:01:11.361Z")),
            (4086438094985901, Some("+131464-01-26T05:03:05.901Z")),
            (-2552509662311587, Some("-78916-03-10T02:14:48.413Z")),
            (-4832840008813435, Some("-151177-05-25T17:59:46.565Z")),
            (-2479640865230331, Some("-76607-04-22T22:46:09.669Z")),
            (6622958170081024, Some("+211843-03-11T10:48:01.024Z")),
            (1902717105914147, Some("+62264-09-14T17:25:14.147Z")),
            (1766834045240027, Some("+57958-09-29T02:47:20.027Z")),
            (6643896939610306, Some("+212506-09-18T07:40:10.306Z")),
            (-3954277322062128, Some("-123337-12-10T08:45:37.872Z")),
            (-7844380482376762, Some("-246609-06-24T05:33:43.238Z")),
            (6813488534476491, Some("+217880-11-09T00:01:16.491Z")),
            (6177673219572605, Some("+197732-09-02T10:46:12.605Z")),
            (-2471353101563468, Some("-76345-12-09T03:20:36.532Z")),
            (2860635459789303, Some("+92619-12-06T17:03:09.303Z")),
            (-2627737287450627, Some("-81300-04-27T23:42:29.373Z")),
            (-129084625857263, Some("-2121-06-21T23:29:02.737Z")),
            (7001386698379592, Some("+223835-02-11T06:26:19.592Z")),
            (7502288874172454, Some("+239708-01-27T03:42:52.454Z")),
            (3955610109417410, Some("+127318-04-18T09:56:57.410Z")),
            (-6592230927147518, Some("-206930-07-08T22:27:32.482Z")),
            (-90237519515095, Some("-0890-06-28T06:21:24.905Z")),
            (8113150714218314, Some("+259065-07-06T08:10:18.314Z")),
            (613593659985698, Some("+21414-01-04T11:19:45.698Z")),
            (-8074035803019819, Some("-253887-12-28T12:56:20.181Z")),
            (6152236159314240, Some("+196926-08-09T00:41:54.240Z")),
            (-2691547529904608, Some("-83322-04-03T12:21:35.392Z")),
            (2106377630816044, Some("+68718-06-14T17:26:56.044Z")),
            (-1877293981083492, Some("-57520-12-02T09:41:56.508Z")),
            (-7831404920565651, Some("-246198-08-29T08:17:14.349Z")),
            (70901599268695, Some("4216-10-13T08:41:08.695Z")),
            (4797433569218093, Some("+153994-08-14T11:53:38.093Z")),
            (5779161347352655, Some("+185104-05-02T12:29:12.655Z")),
            (-7206259305798152, Some("-226388-09-24T23:56:41.848Z")),
            (-7306273369515851, Some("-229557-05-31T19:34:44.149Z")),
            (-6849417106267670, Some("-215080-08-12T01:08:52.330Z")),
            (-6120838574906164, Some("-191992-05-06T22:31:33.836Z")),
            (-6115586814595135, Some("-191826-10-08T04:50:04.865Z")),
            (4739083209095792, Some("+152145-07-27T02:31:35.792Z")),
            (3602221730353841, Some("+116119-11-12T03:19:13.841Z")),
            (3989399956110952, Some("+128389-01-19T14:28:30.952Z")),
            (-2108503226279621, Some("-64846-03-12T11:22:00.379Z")),
            (-4923222470321572, Some("-154041-04-17T10:41:18.428Z")),
            (-2775693340932270, Some("-85989-10-12T15:57:47.730Z")),
            (3785343327018920, Some("+121922-10-04T01:30:18.920Z")),
            (-1790922841674097, Some("-54783-11-30T08:52:05.903Z")),
            (-813192592967736, Some("-23800-12-14T16:37:12.264Z")),
            (-6186225908835272, Some("-194064-04-22T02:12:44.728Z")),
            (-3806568140295893, Some("-118656-08-28T09:01:44.107Z")),
            (6571578689768406, Some("+210215-01-15T12:56:08.406Z")),
            (586235801000, Some("1988-07-30T03:16:41.000Z")),
            (1126872957760938, Some("+37679-03-08T02:02:40.938Z")),
            (-5815011232107289, Some("-182301-08-18T06:11:32.711Z")),
            (-3221835581611851, Some("-100126-02-04T07:46:28.149Z")),
            (-2123004976889064, Some("-65306-08-26T03:18:30.936Z")),
            (6715389553005097, Some("+214772-03-23T02:56:45.097Z")),
            (-1901209443574658, Some("-58277-01-27T01:40:25.342Z")),
            (-3263168089444808, Some("-101436-04-26T19:35:55.192Z")),
            (-300824594426655, Some("-7563-03-31T20:39:33.345Z")),
            (-8211006876496311, Some("-258227-07-20T04:31:43.689Z")),
            (2331278088193746, Some("+75845-04-06T06:43:13.746Z")),
            (2230627701465825, Some("+72655-10-12T05:57:45.825Z")),
            (-8288216341433937, Some("-260674-11-18T02:56:06.063Z")),
            (3460669614744136, Some("+111634-04-03T11:12:24.136Z")),
            (-1068997574252351, Some("-31906-10-24T21:22:27.649Z")),
            (3362376371863090, Some("+108519-06-20T04:37:43.090Z")),
            (3000462001763567, Some("+97050-11-09T11:09:23.567Z")),
            (-4061192583514879, Some("-126725-12-06T05:01:25.121Z")),
            (-1820320518280314, Some("-55714-05-04T11:35:19.686Z")),
            (-476546322063067, Some("-13132-11-05T13:38:56.933Z")),
            (-1858707664766471, Some("-56931-11-24T19:20:33.529Z")),
            (-1733839092729150, Some("-52974-10-29T21:47:50.850Z")),
            (955237535355876, Some("+32240-04-09T23:49:15.876Z")),
            (5574325986544359, Some("+178613-05-11T21:09:04.359Z")),
            (5554557538128891, Some("+177986-12-03T09:28:48.891Z")),
            (-7007822561711799, Some("-220100-12-11T13:44:48.201Z")),
            (1900952917862235, Some("+62208-10-19T21:11:02.235Z")),
            (6753740200336479, Some("+215987-07-05T08:32:16.479Z")),
            (-672450903571196, Some("-19340-11-17T10:20:28.804Z")),
            (1461405857413088, Some("+48280-02-09T15:30:13.088Z")),
            (-8033597241801906, Some("-252605-06-09T10:36:38.094Z")),
            (2575571039233692, Some("+83586-08-06T23:47:13.692Z")),
            (3234259520205634, Some("+104459-08-09T06:16:45.634Z")),
            (3430262443673015, Some("+110670-09-09T14:47:53.015Z")),
            (-6426897038233305, Some("-201691-09-28T14:42:46.695Z")),
            (7821716680103567, Some("+249830-05-03T05:48:23.567Z")),
            (-534216502781243, Some("-14959-05-09T15:00:18.757Z")),
            (-5284281991344424, Some("-165483-10-08T19:17:35.576Z")),
            (380182329914801, Some("+14017-07-01T10:45:14.801Z")),
            (-693995396053838, Some("-20022-02-28T21:05:46.162Z")),
            (-2238654802362271, Some("-68971-11-08T11:47:17.729Z")),
            (-2642949162473037, Some("-81782-04-11T14:52:06.963Z")),
            (-7315646720293795, Some("-229854-05-20T23:01:46.205Z")),
            (-4501712565652274, Some("-140684-05-29T07:19:07.726Z")),
            (-7388478792404231, Some("-232162-06-06T03:53:15.769Z")),
            (7455362810395678, Some("+238221-01-16T09:59:55.678Z")),
            (-5831453155083076, Some("-182822-08-10T05:21:56.924Z")),
            (-3502335901511270, Some("-109015-05-23T20:14:48.730Z")),
            (-7214481514957200, Some("-226648-03-07T12:57:22.800Z")),
            (3256219129590102, Some("+105155-06-24T09:46:30.102Z")),
            (1867128430456622, Some("+61136-12-11T18:14:16.622Z")),
            (-5656913143768473, Some("-177291-07-24T05:50:31.527Z")),
            (1492306713815363, Some("+49259-04-26T10:43:35.363Z")),
            (685370925075035, Some("+23688-07-15T20:31:15.035Z")),
            (7939261392446573, Some("+253555-03-07T10:47:26.573Z")),
            (-2613662214033942, Some("-80854-05-05T22:19:26.058Z")),
            (678621896819057, Some("+23474-09-03T02:26:59.057Z")),
            (-3954791402015509, Some("-123353-08-26T08:46:24.491Z")),
            (1437896737129817, Some("+47535-02-19T08:18:49.817Z")),
            (-125281123200000, Some("-2000-01-01T00:00:00.000Z")),
            (-122945817600000, Some("-1926-01-01T00:00:00.000Z")),
            (-120610684800000, Some("-1852-01-01T00:00:00.000Z")),
            (-118275465600000, Some("-1778-01-01T00:00:00.000Z")),
            (-115940246400000, Some("-1704-01-01T00:00:00.000Z")),
            (-113605027200000, Some("-1630-01-01T00:00:00.000Z")),
            (-111269808000000, Some("-1556-01-01T00:00:00.000Z")),
            (-108934588800000, Some("-1482-01-01T00:00:00.000Z")),
            (-106599369600000, Some("-1408-01-01T00:00:00.000Z")),
            (-104264150400000, Some("-1334-01-01T00:00:00.000Z")),
            (-101929017600000, Some("-1260-01-01T00:00:00.000Z")),
            (-99593712000000, Some("-1186-01-01T00:00:00.000Z")),
            (-97258492800000, Some("-1112-01-01T00:00:00.000Z")),
            (-94923273600000, Some("-1038-01-01T00:00:00.000Z")),
            (-92588140800000, Some("-0964-01-01T00:00:00.000Z")),
            (-90252921600000, Some("-0890-01-01T00:00:00.000Z")),
            (-87917702400000, Some("-0816-01-01T00:00:00.000Z")),
            (-85582396800000, Some("-0742-01-01T00:00:00.000Z")),
            (-83247264000000, Some("-0668-01-01T00:00:00.000Z")),
            (-80912044800000, Some("-0594-01-01T00:00:00.000Z")),
            (-78576825600000, Some("-0520-01-01T00:00:00.000Z")),
            (-76241606400000, Some("-0446-01-01T00:00:00.000Z")),
            (-73906387200000, Some("-0372-01-01T00:00:00.000Z")),
            (-71571168000000, Some("-0298-01-01T00:00:00.000Z")),
            (-69235948800000, Some("-0224-01-01T00:00:00.000Z")),
            (-66900729600000, Some("-0150-01-01T00:00:00.000Z")),
            (-64565596800000, Some("-0076-01-01T00:00:00.000Z")),
            (-62230291200000, Some("-0002-01-01T00:00:00.000Z")),
            (-59895072000000, Some("0072-01-01T00:00:00.000Z")),
            (-57559852800000, Some("0146-01-01T00:00:00.000Z")),
            (-55224720000000, Some("0220-01-01T00:00:00.000Z")),
            (-52889414400000, Some("0294-01-01T00:00:00.000Z")),
            (-50554281600000, Some("0368-01-01T00:00:00.000Z")),
            (-48218976000000, Some("0442-01-01T00:00:00.000Z")),
            (-45883843200000, Some("0516-01-01T00:00:00.000Z")),
            (-43548537600000, Some("0590-01-01T00:00:00.000Z")),
            (-41213404800000, Some("0664-01-01T00:00:00.000Z")),
            (-38878185600000, Some("0738-01-01T00:00:00.000Z")),
            (-36542966400000, Some("0812-01-01T00:00:00.000Z")),
            (-34207660800000, Some("0886-01-01T00:00:00.000Z")),
            (-31872528000000, Some("0960-01-01T00:00:00.000Z")),
            (-29537308800000, Some("1034-01-01T00:00:00.000Z")),
            (-27202176000000, Some("1108-01-01T00:00:00.000Z")),
            (-24866870400000, Some("1182-01-01T00:00:00.000Z")),
            (-22531651200000, Some("1256-01-01T00:00:00.000Z")),
            (-20196432000000, Some("1330-01-01T00:00:00.000Z")),
            (-17861299200000, Some("1404-01-01T00:00:00.000Z")),
            (-15525993600000, Some("1478-01-01T00:00:00.000Z")),
            (-13190860800000, Some("1552-01-01T00:00:00.000Z")),
            (-10855555200000, Some("1626-01-01T00:00:00.000Z")),
            (-8520336000000, Some("1700-01-01T00:00:00.000Z")),
            (-6185116800000, Some("1774-01-01T00:00:00.000Z")),
            (-3849984000000, Some("1848-01-01T00:00:00.000Z")),
            (-1514764800000, Some("1922-01-01T00:00:00.000Z")),
            (820454400000, Some("1996-01-01T00:00:00.000Z")),
            (3155760000000, Some("2070-01-01T00:00:00.000Z")),
            (5490892800000, Some("2144-01-01T00:00:00.000Z")),
            (7826112000000, Some("2218-01-01T00:00:00.000Z")),
            (10161331200000, Some("2292-01-01T00:00:00.000Z")),
            (12496550400000, Some("2366-01-01T00:00:00.000Z")),
            (14831769600000, Some("2440-01-01T00:00:00.000Z")),
            (17166988800000, Some("2514-01-01T00:00:00.000Z")),
            (19502208000000, Some("2588-01-01T00:00:00.000Z")),
            (21837427200000, Some("2662-01-01T00:00:00.000Z")),
            (24172560000000, Some("2736-01-01T00:00:00.000Z")),
            (26507865600000, Some("2810-01-01T00:00:00.000Z")),
            (28843084800000, Some("2884-01-01T00:00:00.000Z")),
            (31178304000000, Some("2958-01-01T00:00:00.000Z")),
        ];
        for (ms, expected) in vectors {
            assert_eq!(
                rfc3339_millis_from_epoch_ms(*ms).as_deref(),
                *expected,
                "ms={ms}"
            );
        }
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
        // Round-trip property over the full sampled range wherever
        // the year renders as 4 digits (the parser's domain).
        let mut round_tripped = 0usize;
        for ms in sampled_ms(5_000) {
            let text = rfc3339_millis_from_epoch_ms(ms).expect("sampled ms in range");
            if text.len() == 24 {
                assert_eq!(
                    UtcInstant::parse_rfc3339(&text),
                    UtcInstant::from_epoch_millis(ms),
                    "ms={ms} text={text}"
                );
                round_tripped += 1;
            }
        }
        assert!(round_tripped > 0);
        // Century/leap boundaries: month starts and the ms before.
        for year in (-2000..=3000).step_by(37) {
            for (month, day) in [(1, 1), (2, 28), (3, 1), (12, 31)] {
                let ms = days_from_civil(year, month, day) * 86_400_000;
                let text = rfc3339_millis_from_epoch_ms(ms).expect("in range");
                assert!(
                    text.contains(&format!("-{month:02}-{day:02}T00:00:00.000Z")),
                    "year={year} text={text}"
                );
                let before = rfc3339_millis_from_epoch_ms(ms - 1).expect("in range");
                assert!(
                    before.ends_with("23:59:59.999Z"),
                    "year={year} text={before}"
                );
            }
        }
    }

    #[test]
    fn parse_rfc3339_known_answers() {
        // Frozen vectors generated from chrono 0.4.45
        // (`DateTime::parse_from_rfc3339`, rendered in UTC as
        // `%.9f` and `%.3f`) before its removal:
        // (input, Some((nanos rendering, millis rendering))).
        #[rustfmt::skip]
        let vectors: &[(&str, Option<(&str, &str)>)] = &[
            ("2015-08-30T12:36:00Z", Some(("2015-08-30T12:36:00.000000000Z", "2015-08-30T12:36:00.000Z"))),
            ("2015-08-30t12:36:00z", Some(("2015-08-30T12:36:00.000000000Z", "2015-08-30T12:36:00.000Z"))),
            ("2015-08-30 12:36:00Z", Some(("2015-08-30T12:36:00.000000000Z", "2015-08-30T12:36:00.000Z"))),
            ("2015-08-30T12:36:00+07:00", Some(("2015-08-30T05:36:00.000000000Z", "2015-08-30T05:36:00.000Z"))),
            ("2015-08-30T12:36:00-05:30", Some(("2015-08-30T18:06:00.000000000Z", "2015-08-30T18:06:00.000Z"))),
            ("2015-08-30T12:36:00+0700", None),
            ("2015-08-30T12:36:00+07", None),
            ("2015-08-30T12:36:00.123456789Z", Some(("2015-08-30T12:36:00.123456789Z", "2015-08-30T12:36:00.123Z"))),
            ("2015-08-30T12:36:00.1234567890Z", Some(("2015-08-30T12:36:00.123456789Z", "2015-08-30T12:36:00.123Z"))),
            ("2015-08-30T12:36:00.0000000001Z", Some(("2015-08-30T12:36:00.000000000Z", "2015-08-30T12:36:00.000Z"))),
            ("2015-08-30T12:36:00.Z", None),
            ("2015-08-30T12:36:00,5Z", None),
            ("2015-06-30T23:59:60Z", Some(("2015-06-30T23:59:60.000000000Z", "2015-06-30T23:59:60.000Z"))),
            ("2015-06-30T23:59:60.5Z", Some(("2015-06-30T23:59:60.500000000Z", "2015-06-30T23:59:60.500Z"))),
            ("2015-06-30T23:59:60.999999999Z", Some(("2015-06-30T23:59:60.999999999Z", "2015-06-30T23:59:60.999Z"))),
            ("2015-08-30T12:36:61Z", None),
            ("2015-08-30T24:00:00Z", None),
            ("2015-08-30T12:60:00Z", None),
            ("+10000-01-01T00:00:00Z", None),
            ("10000-01-01T00:00:00Z", None),
            ("-0001-01-01T00:00:00Z", None),
            ("0000-01-01T00:00:00Z", Some(("0000-01-01T00:00:00.000000000Z", "0000-01-01T00:00:00.000Z"))),
            ("0000-01-01T00:00:00+01:00", Some(("-0001-12-31T23:00:00.000000000Z", "-0001-12-31T23:00:00.000Z"))),
            ("9999-12-31T23:59:60-23:59", Some(("+10000-01-01T23:58:60.000000000Z", "+10000-01-01T23:58:60.000Z"))),
            ("999-01-01T00:00:00Z", None),
            ("0999-01-01T00:00:00Z", Some(("0999-01-01T00:00:00.000000000Z", "0999-01-01T00:00:00.000Z"))),
            ("2015-8-30T12:36:00Z", None),
            ("2015-08-30T1:36:00Z", None),
            ("2015-08-30T12:36:00+24:00", None),
            ("2015-08-30T12:36:00+23:59", Some(("2015-08-29T12:37:00.000000000Z", "2015-08-29T12:37:00.000Z"))),
            ("2015-08-30T12:36:00+07:60", None),
            ("2015-08-30T12:36:00-00:00", Some(("2015-08-30T12:36:00.000000000Z", "2015-08-30T12:36:00.000Z"))),
            ("2015-08-30T12:36:00+00:00:30", None),
            (" 2015-08-30T12:36:00Z", None),
            ("2015-08-30T12:36:00Z ", None),
            ("2015-08-30T12:36:00", None),
            ("2015-08-30T12:36Z", None),
            ("2015-02-29T00:00:00Z", None),
            ("2000-02-29T00:00:00Z", Some(("2000-02-29T00:00:00.000000000Z", "2000-02-29T00:00:00.000Z"))),
            ("1900-02-29T00:00:00Z", None),
            ("2015-13-01T00:00:00Z", None),
            ("2015-00-10T00:00:00Z", None),
            ("2015-08-00T00:00:00Z", None),
            ("2015-08-32T00:00:00Z", None),
            ("20150830T123600Z", None),
            ("2015-08-30", None),
            ("12:36:00Z", None),
            ("2015-08-30_12:36:00Z", None),
            ("Invalid", None),
            ("", None),
        ];
        for (case, expected) in vectors {
            let ours = UtcInstant::parse_rfc3339(case);
            assert_eq!(ours.is_some(), expected.is_some(), "case={case:?}");
            if let (Some(ours), Some((nanos, _))) = (ours, expected) {
                assert_eq!(
                    ours.format_utc("%Y-%m-%dT%H:%M:%S%.9fZ"),
                    *nanos,
                    "case={case:?}"
                );
            }
            assert_eq!(
                parse_rfc3339_utc_iso_millis(case).as_deref(),
                expected.map(|(_, millis)| millis),
                "case={case:?}"
            );
        }
        // Generated valid/invalid dates across leap rules: a
        // `:60` leap second with a +13:45 offset parses exactly
        // when the calendar date exists.
        fn month_len(year: i64, month: u32) -> u32 {
            match month {
                1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
                4 | 6 | 9 | 11 => 30,
                2 if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 => 29,
                2 => 28,
                _ => 0,
            }
        }
        for year in [
            0, 4, 100, 400, 1600, 1700, 1900, 2000, 2023, 2024, 2100, 9999,
        ] {
            for month in 1..=12 {
                for day in [28, 29, 30, 31] {
                    let case = format!("{year:04}-{month:02}-{day:02}T23:59:60.25+13:45");
                    assert_eq!(
                        UtcInstant::parse_rfc3339(&case).is_some(),
                        day <= month_len(year, month),
                        "case={case}"
                    );
                }
            }
        }
    }

    #[test]
    fn parse_rfc3339_iso_millis_known_answers() {
        assert_eq!(
            parse_rfc3339_utc_iso_millis("2015-08-30T19:36:00+07:00").as_deref(),
            Some("2015-08-30T12:36:00.000Z")
        );
        assert_eq!(
            parse_rfc3339_utc_iso_millis("2015-08-30T12:36:00.123456789Z").as_deref(),
            Some("2015-08-30T12:36:00.123Z")
        );
        // Leap second retained, formats back as :60.
        assert_eq!(
            parse_rfc3339_utc_iso_millis("2015-06-30T23:59:60Z").as_deref(),
            Some("2015-06-30T23:59:60.000Z")
        );
        assert_eq!(parse_rfc3339_utc_iso_millis("2015-08-30T12:36Z"), None);
    }

    #[test]
    fn format_utc_known_answers() {
        // Frozen vectors generated from chrono 0.4.45 before its
        // removal: EDGE_MS instants, every 25th of
        // sampled_ms(500), a leap second, and padding cases, each
        // rendered with every format below, in order.
        let formats = [
            "%Y%m%dT%H%M%SZ",
            "%Y-%m-%dT%H:%M:%S%.3fZ",
            "%Y-%m-%d %H:%M:%S%.9f",
            "%a %A %b %B %h %e %k %l %I %P %p",
            "%j %u %w %y %-d %_d %0d %-m",
            "%F %T %R %r %D %v",
            "%s %f %.f %.6f %3f %6f %9f",
            "%z %:z %::z %:::z %Z %% %n %t",
        ];
        #[rustfmt::skip]
        let vectors: &[(i64, u32, [&str; 8])] = &[
            (0, 0, ["19700101T000000Z", "1970-01-01T00:00:00.000Z", "1970-01-01 00:00:00.000000000", "Thu Thursday Jan January Jan  1  0 12 12 am AM", "001 4 4 70 1  1 01 1", "1970-01-01 00:00:00 00:00 12:00:00 AM 01/01/70  1-Jan-1970", "0 000000000  .000000 000 000000 000000000", "+0000 +00:00 +00:00:00 +00 UTC % \n \t", ]),
            (-1, 999000000, ["19691231T235959Z", "1969-12-31T23:59:59.999Z", "1969-12-31 23:59:59.999000000", "Wed Wednesday Dec December Dec 31 23 11 11 pm PM", "365 3 3 69 31 31 31 12", "1969-12-31 23:59:59 23:59 11:59:59 PM 12/31/69 31-Dec-1969", "-1 999000000 .999 .999000 999 999000 999000000", "+0000 +00:00 +00:00:00 +00 UTC % \n \t", ]),
            (0, 1000000, ["19700101T000000Z", "1970-01-01T00:00:00.001Z", "1970-01-01 00:00:00.001000000", "Thu Thursday Jan January Jan  1  0 12 12 am AM", "001 4 4 70 1  1 01 1", "1970-01-01 00:00:00 00:00 12:00:00 AM 01/01/70  1-Jan-1970", "0 001000000 .001 .001000 001 001000 001000000", "+0000 +00:00 +00:00:00 +00 UTC % \n \t", ]),
            (-86400, 0, ["19691231T000000Z", "1969-12-31T00:00:00.000Z", "1969-12-31 00:00:00.000000000", "Wed Wednesday Dec December Dec 31  0 12 12 am AM", "365 3 3 69 31 31 31 12", "1969-12-31 00:00:00 00:00 12:00:00 AM 12/31/69 31-Dec-1969", "-86400 000000000  .000000 000 000000 000000000", "+0000 +00:00 +00:00:00 +00 UTC % \n \t", ]),
            (951782400, 0, ["20000229T000000Z", "2000-02-29T00:00:00.000Z", "2000-02-29 00:00:00.000000000", "Tue Tuesday Feb February Feb 29  0 12 12 am AM", "060 2 2 00 29 29 29 2", "2000-02-29 00:00:00 00:00 12:00:00 AM 02/29/00 29-Feb-2000", "951782400 000000000  .000000 000 000000 000000000", "+0000 +00:00 +00:00:00 +00 UTC % \n \t", ]),
            (-2208988800, 0, ["19000101T000000Z", "1900-01-01T00:00:00.000Z", "1900-01-01 00:00:00.000000000", "Mon Monday Jan January Jan  1  0 12 12 am AM", "001 1 1 00 1  1 01 1", "1900-01-01 00:00:00 00:00 12:00:00 AM 01/01/00  1-Jan-1900", "-2208988800 000000000  .000000 000 000000 000000000", "+0000 +00:00 +00:00:00 +00 UTC % \n \t", ]),
            (-62167219200, 0, ["00000101T000000Z", "0000-01-01T00:00:00.000Z", "0000-01-01 00:00:00.000000000", "Sat Saturday Jan January Jan  1  0 12 12 am AM", "001 6 6 00 1  1 01 1", "0000-01-01 00:00:00 00:00 12:00:00 AM 01/01/00  1-Jan-0000", "-62167219200 000000000  .000000 000 000000 000000000", "+0000 +00:00 +00:00:00 +00 UTC % \n \t", ]),
            (1772956800, 0, ["20260308T080000Z", "2026-03-08T08:00:00.000Z", "2026-03-08 08:00:00.000000000", "Sun Sunday Mar March Mar  8  8  8 08 am AM", "067 7 0 26 8  8 08 3", "2026-03-08 08:00:00 08:00 08:00:00 AM 03/08/26  8-Mar-2026", "1772956800 000000000  .000000 000 000000 000000000", "+0000 +00:00 +00:00:00 +00 UTC % \n \t", ]),
            (1793511600, 0, ["20261101T054000Z", "2026-11-01T05:40:00.000Z", "2026-11-01 05:40:00.000000000", "Sun Sunday Nov November Nov  1  5  5 05 am AM", "305 7 0 26 1  1 01 11", "2026-11-01 05:40:00 05:40 05:40:00 AM 11/01/26  1-Nov-2026", "1793511600 000000000  .000000 000 000000 000000000", "+0000 +00:00 +00:00:00 +00 UTC % \n \t", ]),
            (253402300799, 999000000, ["99991231T235959Z", "9999-12-31T23:59:59.999Z", "9999-12-31 23:59:59.999000000", "Fri Friday Dec December Dec 31 23 11 11 pm PM", "365 5 5 99 31 31 31 12", "9999-12-31 23:59:59 23:59 11:59:59 PM 12/31/99 31-Dec-9999", "253402300799 999000000 .999 .999000 999 999000 999000000", "+0000 +00:00 +00:00:00 +00 UTC % \n \t", ]),
            (253402300800, 0, ["+100000101T000000Z", "+10000-01-01T00:00:00.000Z", "+10000-01-01 00:00:00.000000000", "Sat Saturday Jan January Jan  1  0 12 12 am AM", "001 6 6 00 1  1 01 1", "+10000-01-01 00:00:00 00:00 12:00:00 AM 01/01/00  1-Jan-+10000", "253402300800 000000000  .000000 000 000000 000000000", "+0000 +00:00 +00:00:00 +00 UTC % \n \t", ]),
            (-377705116800, 0, ["-99990101T000000Z", "-9999-01-01T00:00:00.000Z", "-9999-01-01 00:00:00.000000000", "Mon Monday Jan January Jan  1  0 12 12 am AM", "001 1 1 01 1  1 01 1", "-9999-01-01 00:00:00 00:00 12:00:00 AM 01/01/01  1-Jan--9999", "-377705116800 000000000  .000000 000 000000 000000000", "+0000 +00:00 +00:00:00 +00 UTC % \n \t", ]),
            (-8334601228800, 0, ["-2621430101T000000Z", "-262143-01-01T00:00:00.000Z", "-262143-01-01 00:00:00.000000000", "Thu Thursday Jan January Jan  1  0 12 12 am AM", "001 4 4 57 1  1 01 1", "-262143-01-01 00:00:00 00:00 12:00:00 AM 01/01/57  1-Jan--262143", "-8334601228800 000000000  .000000 000 000000 000000000", "+0000 +00:00 +00:00:00 +00 UTC % \n \t", ]),
            (8210266876799, 999000000, ["+2621421231T235959Z", "+262142-12-31T23:59:59.999Z", "+262142-12-31 23:59:59.999000000", "Mon Monday Dec December Dec 31 23 11 11 pm PM", "365 1 1 42 31 31 31 12", "+262142-12-31 23:59:59 23:59 11:59:59 PM 12/31/42 31-Dec-+262142", "8210266876799 999000000 .999 .999000 999 999000 999000000", "+0000 +00:00 +00:00:00 +00 UTC % \n \t", ]),
            (-8207530260343, 26000000, ["-2581170920T191417Z", "-258117-09-20T19:14:17.026Z", "-258117-09-20 19:14:17.026000000", "Thu Thursday Sep September Sep 20 19  7 07 pm PM", "263 4 4 83 20 20 20 9", "-258117-09-20 19:14:17 19:14 07:14:17 PM 09/20/83 20-Sep--258117", "-8207530260343 026000000 .026 .026000 026 026000 026000000", "+0000 +00:00 +00:00:00 +00 UTC % \n \t", ]),
            (5588607822011, 206000000, ["+1790651206T214011Z", "+179065-12-06T21:40:11.206Z", "+179065-12-06 21:40:11.206000000", "Wed Wednesday Dec December Dec  6 21  9 09 pm PM", "340 3 3 65 6  6 06 12", "+179065-12-06 21:40:11 21:40 09:40:11 PM 12/06/65  6-Dec-+179065", "5588607822011 206000000 .206 .206000 206 206000 206000000", "+0000 +00:00 +00:00:00 +00 UTC % \n \t", ]),
            (5884146478649, 286000000, ["+1884310307T045729Z", "+188431-03-07T04:57:29.286Z", "+188431-03-07 04:57:29.286000000", "Fri Friday Mar March Mar  7  4  4 04 am AM", "066 5 5 31 7  7 07 3", "+188431-03-07 04:57:29 04:57 04:57:29 AM 03/07/31  7-Mar-+188431", "5884146478649 286000000 .286 .286000 286 286000 286000000", "+0000 +00:00 +00:00:00 +00 UTC % \n \t", ]),
            (-4026058494233, 87000000, ["-1256110414T181607Z", "-125611-04-14T18:16:07.087Z", "-125611-04-14 18:16:07.087000000", "Fri Friday Apr April Apr 14 18  6 06 pm PM", "104 5 5 89 14 14 14 4", "-125611-04-14 18:16:07 18:16 06:16:07 PM 04/14/89 14-Apr--125611", "-4026058494233 087000000 .087 .087000 087 087000 087000000", "+0000 +00:00 +00:00:00 +00 UTC % \n \t", ]),
            (-5392285884256, 447000000, ["-1689050406T175544Z", "-168905-04-06T17:55:44.447Z", "-168905-04-06 17:55:44.447000000", "Sat Saturday Apr April Apr  6 17  5 05 pm PM", "096 6 6 95 6  6 06 4", "-168905-04-06 17:55:44 17:55 05:55:44 PM 04/06/95  6-Apr--168905", "-5392285884256 447000000 .447 .447000 447 447000 447000000", "+0000 +00:00 +00:00:00 +00 UTC % \n \t", ]),
            (8200796349115, 467000000, ["+2618421122T095155Z", "+261842-11-22T09:51:55.467Z", "+261842-11-22 09:51:55.467000000", "Tue Tuesday Nov November Nov 22  9  9 09 am AM", "326 2 2 42 22 22 22 11", "+261842-11-22 09:51:55 09:51 09:51:55 AM 11/22/42 22-Nov-+261842", "8200796349115 467000000 .467 .467000 467 467000 467000000", "+0000 +00:00 +00:00:00 +00 UTC % \n \t", ]),
            (-669465894730, 488000000, ["-192450622T032750Z", "-19245-06-22T03:27:50.488Z", "-19245-06-22 03:27:50.488000000", "Wed Wednesday Jun June Jun 22  3  3 03 am AM", "173 3 3 55 22 22 22 6", "-19245-06-22 03:27:50 03:27 03:27:50 AM 06/22/55 22-Jun--19245", "-669465894730 488000000 .488 .488000 488 488000 488000000", "+0000 +00:00 +00:00:00 +00 UTC % \n \t", ]),
            (3180598487564, 168000000, ["+1027590226T115244Z", "+102759-02-26T11:52:44.168Z", "+102759-02-26 11:52:44.168000000", "Thu Thursday Feb February Feb 26 11 11 11 am AM", "057 4 4 59 26 26 26 2", "+102759-02-26 11:52:44 11:52 11:52:44 AM 02/26/59 26-Feb-+102759", "3180598487564 168000000 .168 .168000 168 168000 168000000", "+0000 +00:00 +00:00:00 +00 UTC % \n \t", ]),
            (-4802348527120, 640000000, ["-1502110819T100120Z", "-150211-08-19T10:01:20.640Z", "-150211-08-19 10:01:20.640000000", "Wed Wednesday Aug August Aug 19 10 10 10 am AM", "231 3 3 89 19 19 19 8", "-150211-08-19 10:01:20 10:01 10:01:20 AM 08/19/89 19-Aug--150211", "-4802348527120 640000000 .640 .640000 640 640000 640000000", "+0000 +00:00 +00:00:00 +00 UTC % \n \t", ]),
            (5379447442236, 488000000, ["+1724371126T041036Z", "+172437-11-26T04:10:36.488Z", "+172437-11-26 04:10:36.488000000", "Thu Thursday Nov November Nov 26  4  4 04 am AM", "330 4 4 37 26 26 26 11", "+172437-11-26 04:10:36 04:10 04:10:36 AM 11/26/37 26-Nov-+172437", "5379447442236 488000000 .488 .488000 488 488000 488000000", "+0000 +00:00 +00:00:00 +00 UTC % \n \t", ]),
            (-6904073197282, 252000000, ["-2168120818T093838Z", "-216812-08-18T09:38:38.252Z", "-216812-08-18 09:38:38.252000000", "Thu Thursday Aug August Aug 18  9  9 09 am AM", "231 4 4 88 18 18 18 8", "-216812-08-18 09:38:38 09:38 09:38:38 AM 08/18/88 18-Aug--216812", "-6904073197282 252000000 .252 .252000 252 252000 252000000", "+0000 +00:00 +00:00:00 +00 UTC % \n \t", ]),
            (-5098650976243, 268000000, ["-1596000307T220917Z", "-159600-03-07T22:09:17.268Z", "-159600-03-07 22:09:17.268000000", "Tue Tuesday Mar March Mar  7 22 10 10 pm PM", "067 2 2 00 7  7 07 3", "-159600-03-07 22:09:17 22:09 10:09:17 PM 03/07/00  7-Mar--159600", "-5098650976243 268000000 .268 .268000 268 268000 268000000", "+0000 +00:00 +00:00:00 +00 UTC % \n \t", ]),
            (7842081546699, 854000000, ["+2504750902T171139Z", "+250475-09-02T17:11:39.854Z", "+250475-09-02 17:11:39.854000000", "Mon Monday Sep September Sep  2 17  5 05 pm PM", "245 1 1 75 2  2 02 9", "+250475-09-02 17:11:39 17:11 05:11:39 PM 09/02/75  2-Sep-+250475", "7842081546699 854000000 .854 .854000 854 854000 854000000", "+0000 +00:00 +00:00:00 +00 UTC % \n \t", ]),
            (-4857037362261, 492000000, ["-1519440811T185539Z", "-151944-08-11T18:55:39.492Z", "-151944-08-11 18:55:39.492000000", "Fri Friday Aug August Aug 11 18  6 06 pm PM", "224 5 5 56 11 11 11 8", "-151944-08-11 18:55:39 18:55 06:55:39 PM 08/11/56 11-Aug--151944", "-4857037362261 492000000 .492 .492000 492 492000 492000000", "+0000 +00:00 +00:00:00 +00 UTC % \n \t", ]),
            (-3271773887609, 9000000, ["-1017090812T160631Z", "-101709-08-12T16:06:31.009Z", "-101709-08-12 16:06:31.009000000", "Wed Wednesday Aug August Aug 12 16  4 04 pm PM", "224 3 3 91 12 12 12 8", "-101709-08-12 16:06:31 16:06 04:06:31 PM 08/12/91 12-Aug--101709", "-3271773887609 009000000 .009 .009000 009 009000 009000000", "+0000 +00:00 +00:00:00 +00 UTC % \n \t", ]),
            (2240182865919, 362000000, ["+729580727T101839Z", "+72958-07-27T10:18:39.362Z", "+72958-07-27 10:18:39.362000000", "Thu Thursday Jul July Jul 27 10 10 10 am AM", "208 4 4 58 27 27 27 7", "+72958-07-27 10:18:39 10:18 10:18:39 AM 07/27/58 27-Jul-+72958", "2240182865919 362000000 .362 .362000 362 362000 362000000", "+0000 +00:00 +00:00:00 +00 UTC % \n \t", ]),
            (7926408846638, 556000000, ["+2531471125T031038Z", "+253147-11-25T03:10:38.556Z", "+253147-11-25 03:10:38.556000000", "Tue Tuesday Nov November Nov 25  3  3 03 am AM", "329 2 2 47 25 25 25 11", "+253147-11-25 03:10:38 03:10 03:10:38 AM 11/25/47 25-Nov-+253147", "7926408846638 556000000 .556 .556000 556 556000 556000000", "+0000 +00:00 +00:00:00 +00 UTC % \n \t", ]),
            (-3892451889083, 432000000, ["-1213770210T120837Z", "-121377-02-10T12:08:37.432Z", "-121377-02-10 12:08:37.432000000", "Mon Monday Feb February Feb 10 12 12 12 pm PM", "041 1 1 23 10 10 10 2", "-121377-02-10 12:08:37 12:08 12:08:37 PM 02/10/23 10-Feb--121377", "-3892451889083 432000000 .432 .432000 432 432000 432000000", "+0000 +00:00 +00:00:00 +00 UTC % \n \t", ]),
            (7920659197114, 379000000, ["+2529650912T061834Z", "+252965-09-12T06:18:34.379Z", "+252965-09-12 06:18:34.379000000", "Thu Thursday Sep September Sep 12  6  6 06 am AM", "255 4 4 65 12 12 12 9", "+252965-09-12 06:18:34 06:18 06:18:34 AM 09/12/65 12-Sep-+252965", "7920659197114 379000000 .379 .379000 379 379000 379000000", "+0000 +00:00 +00:00:00 +00 UTC % \n \t", ]),
            (-2023356253064, 687000000, ["-621480523T202216Z", "-62148-05-23T20:22:16.687Z", "-62148-05-23 20:22:16.687000000", "Sun Sunday May May May 23 20  8 08 pm PM", "144 7 0 52 23 23 23 5", "-62148-05-23 20:22:16 20:22 08:22:16 PM 05/23/52 23-May--62148", "-2023356253064 687000000 .687 .687000 687 687000 687000000", "+0000 +00:00 +00:00:00 +00 UTC % \n \t", ]),
            (1435708799, 1500000000, ["20150630T235960Z", "2015-06-30T23:59:60.500Z", "2015-06-30 23:59:60.500000000", "Tue Tuesday Jun June Jun 30 23 11 11 pm PM", "181 2 2 15 30 30 30 6", "2015-06-30 23:59:60 23:59 11:59:60 PM 06/30/15 30-Jun-2015", "1435708799 500000000 .500 .500000 500 500000 500000000", "+0000 +00:00 +00:00:00 +00 UTC % \n \t", ]),
            (1420434367, 100000000, ["20150105T050607Z", "2015-01-05T05:06:07.100Z", "2015-01-05 05:06:07.100000000", "Mon Monday Jan January Jan  5  5  5 05 am AM", "005 1 1 15 5  5 05 1", "2015-01-05 05:06:07 05:06 05:06:07 AM 01/05/15  5-Jan-2015", "1420434367 100000000 .100 .100000 100 100000 100000000", "+0000 +00:00 +00:00:00 +00 UTC % \n \t", ]),
            (-62167222800, 0, ["-00011231T230000Z", "-0001-12-31T23:00:00.000Z", "-0001-12-31 23:00:00.000000000", "Fri Friday Dec December Dec 31 23 11 11 pm PM", "365 5 5 99 31 31 31 12", "-0001-12-31 23:00:00 23:00 11:00:00 PM 12/31/99 31-Dec--0001", "-62167222800 000000000  .000000 000 000000 000000000", "+0000 +00:00 +00:00:00 +00 UTC % \n \t", ]),
        ];
        for (secs, nanos, expected) in vectors {
            let instant = UtcInstant {
                secs: *secs,
                nanos: *nanos,
            };
            for (fmt, expected) in formats.iter().zip(expected.iter()) {
                assert_eq!(
                    instant.format_utc(fmt),
                    *expected,
                    "secs={secs} nanos={nanos} fmt={fmt}"
                );
            }
        }
    }

    #[test]
    #[should_panic(expected = "unsupported format specifier")]
    fn format_utc_unsupported_specifier_panics() {
        // Chrono panicked too (Display error in to_string).
        let _ = UtcInstant::epoch().format_utc("%Q");
    }

    #[test]
    fn utc_instant_parse_and_format() {
        let dt = UtcInstant::parse_rfc3339("2015-08-30T12:36:00Z").unwrap();
        assert_eq!(dt.format_utc("%Y%m%dT%H%M%SZ"), "20150830T123600Z");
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
        assert_eq!(UtcInstant::from_epoch_millis(MIN_EPOCH_MS - 1), None);
        assert_eq!(UtcInstant::from_epoch_millis(MAX_EPOCH_MS + 1), None);
        // Sub-millisecond precision and leap seconds stay distinct.
        assert_ne!(
            UtcInstant::parse_rfc3339("2015-08-30T12:36:00.000000001Z"),
            UtcInstant::parse_rfc3339("2015-08-30T12:36:00Z")
        );
        assert_ne!(
            UtcInstant::parse_rfc3339("2015-06-30T23:59:60Z"),
            UtcInstant::parse_rfc3339("2015-07-01T00:00:00Z")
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
        assert_eq!(
            parse_rfc3339_utc_iso_millis(&now).as_deref(),
            Some(now.as_str())
        );
    }

    mod windows {
        use super::super::windows_zone::{SystemTimeFields, TzInfoFields, offset_at, ref_year};
        use super::days_from_civil;

        fn rule(month: u16, day_of_week: u16, nth: u16, hour: u16) -> SystemTimeFields {
            SystemTimeFields {
                month,
                day_of_week,
                day: nth,
                hour,
                ..SystemTimeFields::default()
            }
        }

        /// US Eastern as `GetTimeZoneInformationForYear` reports
        /// it: Bias 300 (EST = UTC-5), DaylightBias -60 (EDT =
        /// UTC-4), DST from 2nd Sunday of March 02:00 standard
        /// to 1st Sunday of November 02:00 daylight.
        fn eastern() -> TzInfoFields {
            TzInfoFields {
                bias: 300,
                standard_date: rule(11, 0, 1, 2),
                standard_bias: 0,
                daylight_date: rule(3, 0, 2, 2),
                daylight_bias: -60,
            }
        }

        #[test]
        fn windows_zone_northern_dst_known_answers() {
            let tz = eastern();
            // 2026-03-08T06:59:59Z still EST, 07:00:00Z EDT.
            assert_eq!(offset_at(1_772_953_199, &tz), Some(-18_000));
            assert_eq!(offset_at(1_772_953_200, &tz), Some(-14_400));
            // 2026-11-01T05:59:59Z EDT, 06:00:00Z EST.
            assert_eq!(offset_at(1_793_512_799, &tz), Some(-14_400));
            assert_eq!(offset_at(1_793_512_800, &tz), Some(-18_000));
            // Mid-season.
            assert_eq!(offset_at(1_767_225_600, &tz), Some(-18_000)); // 2026-01-01Z
            assert_eq!(offset_at(1_782_864_000, &tz), Some(-14_400)); // 2026-07-01Z
            // Rules resolve in the instant's unclamped year, as
            // chrono did: year 0 follows the same March/November
            // rules, and so does year 10000.
            let year0_july = days_from_civil(0, 7, 1) * 86_400;
            assert_eq!(offset_at(year0_july, &tz), Some(-14_400));
            let year0_jan = days_from_civil(0, 1, 1) * 86_400;
            assert_eq!(offset_at(year0_jan, &tz), Some(-18_000));
            assert_eq!(offset_at(253_402_300_800, &tz), Some(-18_000)); // 10000-01-01Z
        }

        #[test]
        fn windows_zone_southern_dst_and_fixed() {
            // Sydney: Bias -600 (AEST = UTC+10), DaylightBias -60
            // (AEDT = UTC+11), DST 1st Sunday Oct 02:00 standard
            // to 1st Sunday Apr 03:00 daylight.
            let sydney = TzInfoFields {
                bias: -600,
                standard_date: rule(4, 0, 1, 3),
                standard_bias: 0,
                daylight_date: rule(10, 0, 1, 2),
                daylight_bias: -60,
            };
            assert_eq!(offset_at(1_767_225_600, &sydney), Some(39_600)); // Jan: AEDT
            assert_eq!(offset_at(1_782_864_000, &sydney), Some(36_000)); // Jul: AEST

            // No transitions (zero dates): standard offset always,
            // even though a daylight bias is present.
            let tokyo = TzInfoFields {
                bias: -540,
                daylight_bias: -60,
                ..TzInfoFields::default()
            };
            assert_eq!(offset_at(0, &tokyo), Some(32_400));
            assert_eq!(offset_at(1_782_864_000, &tokyo), Some(32_400));
            assert_eq!(offset_at(-62_167_219_200, &tokyo), Some(32_400));
        }

        #[test]
        fn windows_zone_single_transition_and_concrete_dates() {
            // Only a daylight transition: standard before it,
            // daylight after (chrono's one-transition arms).
            let mut tz = eastern();
            tz.standard_date = SystemTimeFields::default();
            assert_eq!(offset_at(1_772_953_199, &tz), Some(-18_000));
            assert_eq!(offset_at(1_772_953_200, &tz), Some(-14_400));
            assert_eq!(offset_at(1_793_512_800, &tz), Some(-14_400));
            // Only a standard transition: daylight before it.
            let mut tz = eastern();
            tz.daylight_date = SystemTimeFields::default();
            assert_eq!(offset_at(1_793_512_799, &tz), Some(-14_400));
            assert_eq!(offset_at(1_793_512_800, &tz), Some(-18_000));
            assert_eq!(offset_at(1_767_225_600, &tz), Some(-14_400));

            // Concrete transition dates are used as-is in every
            // year (chrono quirk): with both transitions pinned
            // to 2026, all of 2027 is standard time.
            let concrete = TzInfoFields {
                bias: 300,
                standard_date: SystemTimeFields {
                    year: 2026,
                    month: 11,
                    day: 1,
                    hour: 2,
                    ..SystemTimeFields::default()
                },
                standard_bias: 0,
                daylight_date: SystemTimeFields {
                    year: 2026,
                    month: 3,
                    day: 8,
                    hour: 2,
                    ..SystemTimeFields::default()
                },
                daylight_bias: -60,
            };
            assert_eq!(offset_at(1_772_953_200, &concrete), Some(-14_400));
            let in_2027_july = days_from_civil(2027, 7, 1) * 86_400;
            assert_eq!(offset_at(in_2027_july, &concrete), Some(-18_000));
        }

        #[test]
        fn windows_zone_rule_resolution_edges() {
            // 5th weekday falls back to the 4th: February 2026
            // has Mondays on 2/9/16/23 only, so a "5th Monday"
            // daylight start resolves to Feb 23, 02:00 EST =
            // 07:00Z.
            let mut tz = eastern();
            tz.daylight_date = rule(2, 1, 5, 2);
            let start = days_from_civil(2026, 2, 23) * 86_400 + 7 * 3600;
            assert_eq!(offset_at(start - 1, &tz), Some(-18_000));
            assert_eq!(offset_at(start, &tz), Some(-14_400));

            // Transition milliseconds count: 02:00:00.500 local
            // is after 07:00:00Z, so that second is still EST.
            let mut tz = eastern();
            tz.daylight_date.milliseconds = 500;
            assert_eq!(offset_at(1_772_953_200, &tz), Some(-18_000));
            assert_eq!(offset_at(1_772_953_201, &tz), Some(-14_400));

            // Leap-representation transition time (second == 59,
            // milliseconds == 1500, which chrono's NaiveTime
            // accepted) orders before the next minute.
            let mut tz = eastern();
            tz.daylight_date = SystemTimeFields {
                year: 2026,
                month: 3,
                day: 8,
                hour: 1,
                minute: 59,
                second: 59,
                milliseconds: 1500,
                ..SystemTimeFields::default()
            };
            assert_eq!(offset_at(1_772_953_199, &tz), Some(-18_000));
            assert_eq!(offset_at(1_772_953_200, &tz), Some(-14_400));
        }

        #[test]
        fn windows_zone_invalid_inputs_are_none() {
            // Each of these made chrono return
            // MappedLocalTime::None (panic at the facade).
            let base = eastern();
            let mut cases: Vec<TzInfoFields> = Vec::new();
            let mut tz = base;
            tz.daylight_date.month = 13;
            cases.push(tz);
            let mut tz = base;
            tz.daylight_date.day_of_week = 7;
            cases.push(tz);
            let mut tz = base;
            tz.daylight_date.day = 0; // rule nth must be 1..=5
            cases.push(tz);
            let mut tz = base;
            tz.daylight_date.day = 6;
            cases.push(tz);
            let mut tz = base;
            tz.daylight_date.hour = 24;
            cases.push(tz);
            let mut tz = base;
            tz.daylight_date.minute = 60;
            cases.push(tz);
            let mut tz = base;
            tz.daylight_date.second = 60; // NaiveTime rejected :60 here
            cases.push(tz);
            let mut tz = base;
            tz.daylight_date.milliseconds = 1000; // only valid at second 59
            cases.push(tz);
            let mut tz = base;
            tz.daylight_date.second = 59;
            tz.daylight_date.milliseconds = 2000;
            cases.push(tz);
            let mut tz = base;
            tz.standard_date = SystemTimeFields {
                year: 2026,
                month: 2,
                day: 30, // concrete date that does not exist
                ..SystemTimeFields::default()
            };
            cases.push(tz);
            let mut tz = base;
            tz.standard_date = SystemTimeFields {
                year: 2026,
                month: 0,                      // nonzero year + zero month is invalid,
                ..SystemTimeFields::default()  // not "no transition"
            };
            cases.push(tz);
            // Bias overflow and ±24h offsets are rejected, and
            // both biases are validated even with no transitions.
            let mut tz = base;
            tz.bias = i32::MAX;
            tz.standard_bias = 1;
            cases.push(tz);
            let mut tz = base;
            tz.bias = 1440; // exactly -24h
            tz.daylight_bias = 0;
            cases.push(tz);
            let mut tz = base;
            tz.bias = -1440; // exactly +24h
            tz.daylight_bias = 0;
            cases.push(tz);
            let tz = TzInfoFields {
                bias: -540,
                daylight_bias: i32::MAX,
                ..TzInfoFields::default()
            };
            cases.push(tz);
            for tz in cases {
                assert_eq!(offset_at(1_782_864_000, &tz), None, "tz={tz:?}");
            }
            // Just inside ±24h is accepted (1439 minutes).
            let tz = TzInfoFields {
                bias: 1439,
                ..TzInfoFields::default()
            };
            assert_eq!(offset_at(0, &tz), Some(-86_340));
            let tz = TzInfoFields {
                bias: -1439,
                ..TzInfoFields::default()
            };
            assert_eq!(offset_at(0, &tz), Some(86_340));
        }

        #[test]
        fn windows_ref_year_clamps_to_api_range() {
            assert_eq!(ref_year(-262_143), 1601);
            assert_eq!(ref_year(0), 1601);
            assert_eq!(ref_year(1601), 1601);
            assert_eq!(ref_year(2026), 2026);
            assert_eq!(ref_year(30827), 30827);
            assert_eq!(ref_year(262_142), 30827);
        }
    }

    #[cfg(unix)]
    mod unix {
        use super::super::unix_zone::test_support::*;

        fn offset(zone: &TestZone, secs: i64) -> i32 {
            zone_offset_at(zone, secs).expect("offset in range")
        }

        #[test]
        fn posix_rule_parsing_strictness() {
            // Valid forms chrono accepted.
            for rule in [
                "EST5",
                "EST5EDT,M3.2.0,M11.1.0",
                "EST5EDT4,J60,J300",
                "EST5EDT,59,299",
                "<+0545>-5:45",
                "XXX-23:59:59",
                "CET-1CEST,M3.5.0,M10.5.0/3",
                "EST5EDT,M3.2.0/24,M11.1.0/0",
                "ABC5DEF4,M1.1.0,M12.5.6",
            ] {
                assert!(
                    parse_rule_zone(rule.as_bytes(), false).is_some(),
                    "rule={rule}"
                );
            }
            // Forms chrono rejected (fall back to host zone).
            for rule in [
                "XXX24", // offset hour > 23
                "XXX-24",
                "XXX23:60",
                "AB5", // name < 3 chars
                "<A>5",
                "ABCDEFGH5",                 // name > 7 chars
                "EST5EDT",                   // DST without rules
                "EST5EDT4",                  // DST offset without rules
                "EST5EDT,M3.2.0/25,M11.1.0", // >24h needs extensions
                "EST5EDT,M3.2.0/-1,M11.1.0", // signed needs extensions
                "EST5EDT,M3.2.0/2s,M11.1.0", // suffix never accepted
                "EST5EDT,M13.2.0,M11.1.0",
                "EST5EDT,M3.6.0,M11.1.0",
                "EST5EDT,J0,J300",
                "EST5EDT,J366,J300",
                "EST5EDT,366,300",
                "EST5EDT,M3.2.0",
                "EST5EDT,M3.2.0,M11.1.0x",
                "",
                "5EST",
            ] {
                assert!(
                    parse_rule_zone(rule.as_bytes(), false).is_none(),
                    "rule={rule}"
                );
            }
            // Extensions (TZif v3 footer): signed and >24h times.
            assert!(parse_rule_zone(b"EST5EDT,M3.2.0/25,M11.1.0", true).is_some());
            assert!(parse_rule_zone(b"EST5EDT,M3.2.0/-167,M11.1.0", true).is_some());
            assert!(parse_rule_zone(b"EST5EDT,M3.2.0/168,M11.1.0", true).is_none());
            assert!(parse_rule_zone(b"EST5EDT,M3.2.0/2s,M11.1.0", true).is_none());
        }

        #[test]
        fn posix_rule_evaluation() {
            let ny = parse_rule_zone(b"EST5EDT,M3.2.0,M11.1.0", false).unwrap();
            // 2026-03-08T06:59:59Z still EST, 07:00:00Z EDT.
            assert_eq!(offset(&ny, 1_772_953_199), -18_000);
            assert_eq!(offset(&ny, 1_772_953_200), -14_400);
            // 2026-11-01T05:59:59Z EDT, 06:00:00Z EST.
            assert_eq!(offset(&ny, 1_793_512_799), -14_400);
            assert_eq!(offset(&ny, 1_793_512_800), -18_000);
            // Far past/future years follow the rule (chrono did too).
            assert_eq!(offset(&ny, -62_167_219_200), -18_000); // year 0, Jan
            assert_eq!(offset(&ny, 253_402_300_800), -18_000); // year 10000, Jan

            // Southern hemisphere: DST spans the year boundary.
            let sydney = parse_rule_zone(b"AEST-10AEDT,M10.1.0,M4.1.0", false).unwrap();
            assert_eq!(offset(&sydney, 1_767_225_600), 39_600); // 2026-01-01Z
            assert_eq!(offset(&sydney, 1_782_864_000), 36_000); // 2026-07-01Z

            // Negative DST (Ireland-style): std is summer.
            let dublin = parse_rule_zone(b"IST-1GMT0,M10.5.0,M3.5.0/1", false).unwrap();
            assert_eq!(offset(&dublin, 1_782_864_000), 3_600); // July
            assert_eq!(offset(&dublin, 1_767_225_600), 0); // January

            let fixed = parse_rule_zone(b"<+0545>-5:45", false).unwrap();
            assert_eq!(offset(&fixed, 0), 20_700);
            assert_eq!(offset(&fixed, -62_167_219_200), 20_700);
        }

        /// Build a minimal TZif file: one type, no transitions,
        /// given footer. `version` 0 = v1 only.
        fn tzif(version: u8, offset_secs: i32, footer: &[u8]) -> Vec<u8> {
            fn block(version: u8, offset_secs: i32) -> Vec<u8> {
                let mut b = b"TZif".to_vec();
                b.push(version);
                b.extend_from_slice(&[0; 15]);
                for count in [0u32, 0, 0, 0, 1, 4] {
                    b.extend_from_slice(&count.to_be_bytes());
                }
                b.extend_from_slice(&offset_secs.to_be_bytes());
                b.extend_from_slice(&[0, 0]);
                b.extend_from_slice(b"XXX\0");
                b
            }
            if version == 0 {
                block(0, offset_secs)
            } else {
                let mut b = block(version, offset_secs);
                b.extend_from_slice(&block(version, offset_secs));
                b.extend_from_slice(footer);
                b
            }
        }

        #[test]
        fn tzif_parsing_strictness() {
            let zone = parse_tzif_zone(&tzif(b'2', 3600, b"\n\n")).unwrap();
            assert_eq!(offset(&zone, 0), 3600);
            let zone = parse_tzif_zone(&tzif(0, -18_000, b"")).unwrap();
            assert_eq!(offset(&zone, 0), -18_000);
            // v4 rejected, as chrono rejected it.
            assert!(parse_tzif_zone(&tzif(b'4', 3600, b"\n\n")).is_none());
            // Footer must be \n...\n, no leading ':'.
            assert!(parse_tzif_zone(&tzif(b'2', 3600, b"XXX-1\n")).is_none());
            assert!(parse_tzif_zone(&tzif(b'2', 3600, b"\n:XXX-1\n")).is_none());
            assert!(
                parse_tzif_zone(&tzif(b'2', 3600, b"\nXXX-1YYY,M3.2.0/2s,M11.1.0\n")).is_none()
            );
            // Footer extensions only on v3.
            assert!(
                parse_tzif_zone(&tzif(b'2', 3600, b"\nXXX-1YYY,M3.2.0/25,M11.1.0\n")).is_none()
            );
            assert!(
                parse_tzif_zone(&tzif(b'3', 3600, b"\nXXX-1YYY,M3.2.0/25,M11.1.0\n")).is_some()
            );
            // Garbage and truncation rejected, never panic.
            assert!(parse_tzif_zone(b"").is_none());
            assert!(parse_tzif_zone(b"TZif").is_none());
            assert!(parse_tzif_zone(&tzif(b'2', 3600, b"\n\n")[..30]).is_none());
        }

        #[test]
        fn zone_resolution_known_answers() {
            // Empty TZ = UTC.
            let zone = zone_from_env_value(Some("")).unwrap();
            assert_eq!(offset(&zone, 0), 0);
            // POSIX rule, ASCII-trimmed.
            let zone = zone_from_env_value(Some(" EST5 ")).unwrap();
            assert_eq!(offset(&zone, 0), -18_000);
            // Invalid name / rule = fallback (None here).
            assert!(zone_from_env_value(Some("Invalid/Zone")).is_none());
            assert!(zone_from_env_value(Some("XXX24")).is_none());
            assert!(zone_from_env_value(Some(":/nonexistent/tzfile")).is_none());
            // Zoneinfo file by name, :name, and absolute path, when
            // the host has tzdata (CI/dev hosts do).
            if std::path::Path::new("/usr/share/zoneinfo/Asia/Tokyo").exists() {
                for tz in [
                    "Asia/Tokyo",
                    ":Asia/Tokyo",
                    ":/usr/share/zoneinfo/Asia/Tokyo",
                    "/usr/share/zoneinfo/Asia/Tokyo",
                ] {
                    let zone = zone_from_env_value(Some(tz)).unwrap();
                    assert_eq!(offset(&zone, 0), 32_400, "tz={tz}");
                    // LMT before first transition = first type.
                    assert_eq!(offset(&zone, -5_364_662_400), 33_539, "tz={tz}");
                }
            }
            if std::path::Path::new("/usr/share/zoneinfo/EST5EDT").exists() {
                // Found as a file, not parsed as a rule (rule form
                // without DST rules would be rejected).
                let zone = zone_from_env_value(Some("EST5EDT")).unwrap();
                assert_eq!(offset(&zone, 1_772_956_800), -14_400);
            }
        }

        #[test]
        fn system_zoneinfo_files_parse_and_offsets_known() {
            // Every TZif file the host ships must parse (chrono
            // would have fallen back on any it rejected; if a
            // future tzdata adds v4 files this test flags the
            // divergence instead of silently changing zones).
            let root = std::path::Path::new("/usr/share/zoneinfo");
            if !root.exists() {
                return;
            }
            let mut stack = vec![root.to_path_buf()];
            let mut parsed = 0usize;
            while let Some(dir) = stack.pop() {
                let Ok(entries) = std::fs::read_dir(&dir) else {
                    continue;
                };
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.is_dir() {
                        stack.push(path);
                        continue;
                    }
                    let Ok(bytes) = std::fs::read(&path) else {
                        continue;
                    };
                    if !bytes.starts_with(b"TZif") {
                        continue;
                    }
                    assert!(
                        parse_tzif_zone(&bytes).is_some(),
                        "zone file rejected: {}",
                        path.display()
                    );
                    parsed += 1;
                }
            }
            assert!(parsed > 100, "parsed only {parsed} zone files");

            // Known answers incl. LMT, half/quarter-hour, negative
            // DST, and a date-line skip.
            let known: &[(&str, i64, i32)] = &[
                ("America/New_York", 0, -18_000),
                ("America/New_York", -5_364_662_400, -17_762), // LMT
                ("Asia/Ho_Chi_Minh", 0, 28_800),
                ("Asia/Ho_Chi_Minh", -2_208_988_800, 25_590), // LMT +07:06:30
                ("Asia/Kathmandu", 0, 19_800),
                ("Asia/Kathmandu", 1_767_225_600, 20_700),
                ("Australia/Lord_Howe", 1_767_225_600, 39_600),
                ("Australia/Lord_Howe", 1_782_864_000, 37_800),
                ("Pacific/Chatham", 1_767_225_600, 49_500),
                ("Europe/Dublin", 1_767_225_600, 0),
                ("Europe/Dublin", 1_782_864_000, 3_600),
                // Samoa skipped 2011-12-30: -10 -> +14.
                ("Pacific/Apia", 1_325_239_199, -36_000),
                ("Pacific/Apia", 1_325_239_200, 50_400),
                ("Etc/UTC", 0, 0),
            ];
            for (name, secs, expected) in known {
                let path = root.join(name);
                if !path.exists() {
                    continue;
                }
                let zone = parse_tzif_zone(&std::fs::read(&path).unwrap()).unwrap();
                assert_eq!(offset(&zone, *secs), *expected, "{name}@{secs}");
                // Footer rule governs far-future years.
                let _ = offset(&zone, 253_402_300_800);
                let _ = offset(&zone, -62_167_219_200);
            }
        }
    }
}
