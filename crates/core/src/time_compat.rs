//! The workspace's single date/time seam (chrono migration step 2,
//! see `docs/dependency-audit.md`, RUSTSEC-2026-0543).
//!
//! Step 1 confined every chrono call site to this module. Step 2
//! replaces the implementation behind the same plain-typed facade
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
//! Remaining chrono footprint: Windows only. Chrono's Windows
//! `Local` is a kernel32 FFI call and this crate forbids unsafe
//! code, so `host_offset_at` keeps delegating to chrono under
//! `cfg(windows)`; chrono is also a dev-dependency so the tests
//! below can pin equivalence against it as an oracle. On
//! Linux/macOS the shipped binary contains no chrono. Because
//! `Cargo.lock` still lists chrono (Windows + dev), `cargo audit`
//! still reports the unmaintained warning until the Windows path
//! is replaced and the oracle tests are converted to known
//! answers. Non-Unix non-Windows targets get UTC local time.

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

/// Windows keeps chrono for this one call: its `Local` is a
/// kernel32 FFI conversion and this crate forbids unsafe code.
/// Everything above this seam is internal on Windows too.
#[cfg(windows)]
fn host_offset_at(unix_secs: i64) -> i32 {
    chrono::DateTime::from_timestamp(unix_secs, 0)
        .expect("facade inputs are within the representable range")
        .with_timezone(&chrono::Local)
        .offset()
        .local_minus_utc()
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
    use chrono::{Datelike, Timelike};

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
    fn local_offset_matches_chrono_oracle() {
        // Run under several TZ values (UTC, America/New_York,
        // Asia/Ho_Chi_Minh, EST5EDT,M3.2.0,M11.1.0, invalid) to
        // exercise DST/LMT/fallback offsets; the oracle reads the
        // same host zone.
        let mut cases: Vec<i64> = EDGE_MS.to_vec();
        cases.extend(sampled_ms(2_000));
        // Hourly across both 2026 US DST transitions.
        for base in [1_772_956_800_000i64, 1_793_511_600_000] {
            for h in -72..72 {
                cases.push(base + h * 3_600_000);
            }
        }
        for ms in cases {
            let expected = chrono::DateTime::from_timestamp_millis(ms).map_or(0, |dt| {
                dt.with_timezone(&chrono::Local).offset().local_minus_utc()
            });
            assert_eq!(local_offset_seconds(ms as f64), expected, "ms={ms}");
            if (MIN_EPOCH_MS..MAX_EPOCH_MS).contains(&ms) {
                assert_eq!(
                    local_offset_seconds(ms as f64 + 0.9),
                    expected,
                    "ms={ms}+0.9"
                );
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
    fn local_parts_match_chrono_oracle() {
        let mut cases: Vec<i64> = EDGE_MS.to_vec();
        cases.extend(sampled_ms(2_000));
        for ms in cases {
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
    }

    #[test]
    fn rfc3339_millis_matches_chrono_oracle() {
        let mut cases: Vec<i64> = EDGE_MS.to_vec();
        cases.extend(sampled_ms(5_000));
        // Every Feb 29 / century boundary in a wide year span, and
        // month starts around the epoch.
        for year in (-2000..=3000).step_by(37) {
            for (month, day) in [(1, 1), (2, 28), (3, 1), (12, 31)] {
                let ms = days_from_civil(year, month, day) * 86_400_000;
                cases.push(ms);
                cases.push(ms - 1);
            }
        }
        for ms in cases {
            let expected = chrono::DateTime::from_timestamp_millis(ms)
                .map(|d| d.to_rfc3339_opts(chrono::SecondsFormat::Millis, true));
            assert_eq!(rfc3339_millis_from_epoch_ms(ms), expected, "ms={ms}");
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
    }

    #[test]
    fn parse_rfc3339_matches_chrono_oracle() {
        let cases = [
            "2015-08-30T12:36:00Z",
            "2015-08-30t12:36:00z",
            "2015-08-30 12:36:00Z",
            "2015-08-30T12:36:00+07:00",
            "2015-08-30T12:36:00-05:30",
            "2015-08-30T12:36:00+0700",
            "2015-08-30T12:36:00+07",
            "2015-08-30T12:36:00.123456789Z",
            "2015-08-30T12:36:00.1234567890Z",
            "2015-08-30T12:36:00.0000000001Z",
            "2015-08-30T12:36:00.Z",
            "2015-08-30T12:36:00,5Z",
            "2015-06-30T23:59:60Z",
            "2015-06-30T23:59:60.5Z",
            "2015-06-30T23:59:60.999999999Z",
            "2015-08-30T12:36:61Z",
            "2015-08-30T24:00:00Z",
            "2015-08-30T12:60:00Z",
            "+10000-01-01T00:00:00Z",
            "10000-01-01T00:00:00Z",
            "-0001-01-01T00:00:00Z",
            "0000-01-01T00:00:00Z",
            "0000-01-01T00:00:00+01:00",
            "9999-12-31T23:59:60-23:59",
            "999-01-01T00:00:00Z",
            "0999-01-01T00:00:00Z",
            "2015-8-30T12:36:00Z",
            "2015-08-30T1:36:00Z",
            "2015-08-30T12:36:00+24:00",
            "2015-08-30T12:36:00+23:59",
            "2015-08-30T12:36:00+07:60",
            "2015-08-30T12:36:00-00:00",
            "2015-08-30T12:36:00+00:00:30",
            " 2015-08-30T12:36:00Z",
            "2015-08-30T12:36:00Z ",
            "2015-08-30T12:36:00",
            "2015-08-30T12:36Z",
            "2015-02-29T00:00:00Z",
            "2000-02-29T00:00:00Z",
            "1900-02-29T00:00:00Z",
            "2015-13-01T00:00:00Z",
            "2015-00-10T00:00:00Z",
            "2015-08-00T00:00:00Z",
            "2015-08-32T00:00:00Z",
            "20150830T123600Z",
            "2015-08-30",
            "12:36:00Z",
            "2015-08-30_12:36:00Z",
            "Invalid",
            "",
        ];
        for case in cases {
            let expected = chrono::DateTime::parse_from_rfc3339(case).ok();
            let ours = UtcInstant::parse_rfc3339(case);
            assert_eq!(ours.is_some(), expected.is_some(), "case={case:?}");
            if let (Some(ours), Some(expected)) = (ours, expected) {
                assert_eq!(
                    ours.format_utc("%Y-%m-%dT%H:%M:%S%.9fZ"),
                    expected
                        .with_timezone(&chrono::Utc)
                        .format("%Y-%m-%dT%H:%M:%S%.9fZ")
                        .to_string(),
                    "case={case:?}"
                );
            }
            let expected_iso = expected.map(|dt| {
                dt.with_timezone(&chrono::Utc)
                    .format("%Y-%m-%dT%H:%M:%S%.3fZ")
                    .to_string()
            });
            assert_eq!(
                parse_rfc3339_utc_iso_millis(case),
                expected_iso,
                "case={case:?}"
            );
        }
        // Generated valid/invalid dates across leap rules.
        for year in [
            0, 4, 100, 400, 1600, 1700, 1900, 2000, 2023, 2024, 2100, 9999,
        ] {
            for month in 1..=12 {
                for day in [28, 29, 30, 31] {
                    let case = format!("{year:04}-{month:02}-{day:02}T23:59:60.25+13:45");
                    assert_eq!(
                        UtcInstant::parse_rfc3339(&case).is_some(),
                        chrono::DateTime::parse_from_rfc3339(&case).is_ok(),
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
    fn format_utc_matches_chrono_oracle() {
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
        let mut instants: Vec<UtcInstant> = EDGE_MS
            .iter()
            .filter_map(|&ms| UtcInstant::from_epoch_millis(ms))
            .collect();
        instants.extend(
            sampled_ms(500)
                .iter()
                .filter_map(|&ms| UtcInstant::from_epoch_millis(ms)),
        );
        instants.push(UtcInstant::parse_rfc3339("2015-06-30T23:59:60.5Z").unwrap());
        instants.push(UtcInstant::parse_rfc3339("2015-01-05T05:06:07.100Z").unwrap());
        instants.push(UtcInstant::parse_rfc3339("0000-01-01T00:00:00+01:00").unwrap());
        for instant in instants {
            // Rebuild the chrono oracle instant from our fields;
            // from_timestamp preserves the leap-second nanos.
            let oracle = chrono::DateTime::from_timestamp(instant.secs, instant.nanos)
                .expect("facade range is chrono range");
            for fmt in formats {
                assert_eq!(
                    instant.format_utc(fmt),
                    oracle.format(fmt).to_string(),
                    "secs={} nanos={} fmt={fmt}",
                    instant.secs,
                    instant.nanos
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
        fn zone_resolution_matches_chrono() {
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
