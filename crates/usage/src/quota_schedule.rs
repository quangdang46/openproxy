//! Timezone-aware quota windows / anchored ping schedule (oracle
//! `src/shared/services/quotaPingSchedule.js` + the reset parsing in
//! `open-sse/services/usage/shared.js:parseResetTime`).
//!
//! The previous Rust schedule (server `missing_api_routes`) only knew
//! UTC / fixed offsets: an IANA name such as `America/New_York` silently
//! fell back to UTC, so anchored quota slots fired hours off and never
//! tracked DST. This module reads the system tz database (TZif files
//! under `$TZDIR` / `/usr/share/zoneinfo`, the same data Node's ICU
//! uses), falling back to an embedded copy of the IANA database
//! (`tzdb` crate, raw TZif bytes) where no system zoneinfo exists —
//! notably Windows, which ships none, so IANA names used to resolve
//! to `None` there and quota slots silently fell back to the local
//! zone / UTC. It mirrors the oracle algorithm exactly: wall-clock
//! anchor in the schedule timezone, slots spaced `windowHours`
//! apart in absolute time, a 30-minute grace window for due slots,
//! and the two-pass offset refinement for wall-clock → UTC
//! conversion (DST shifts).
//!
//! All entry points take an injected `now_ms` clock for tests.
//! Instants past the last recorded TZif transition (tzdata currently
//! records through 2037) are evaluated from the POSIX footer rule
//! (`openproxy_core::tz_posix`), so DST keeps tracking indefinitely.

use openproxy_core::tz_posix::{PosixTz, tzif_footer_rule};
use serde_json::Value;

pub const SLOT_GRACE_MS: i64 = 30 * 60 * 1000;
const HOUR_MS: i64 = 3_600_000;
const DAY_MS: i64 = 86_400_000;

// ---------------------------------------------------------------------------
// Civil date helpers (Howard Hinnant's algorithms, as in the server copy).
// ---------------------------------------------------------------------------

fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = if m > 2 { m - 3 } else { m + 9 } as i64;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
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

// ---------------------------------------------------------------------------
// TZif parsing
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct TzType {
    offset_secs: i32,
    is_dst: bool,
}

/// A resolved timezone: IANA zone from the system tz database (or
/// the embedded copy when the system has none), or a fixed offset
/// (`UTC`, `UTC+07:00`, …).
#[derive(Clone, Debug)]
pub struct TimeZone {
    name: String,
    /// `(transition_utc_secs, type_index)` sorted ascending.
    transitions: Vec<(i64, usize)>,
    types: Vec<TzType>,
    /// POSIX TZ footer rule (TZif v2+), evaluated past the last
    /// recorded transition. `None` for fixed offsets / v1 files.
    footer: Option<PosixTz>,
}

fn be_u32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

fn be_i32(b: &[u8], at: usize) -> Option<i32> {
    Some(i32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

fn be_i64(b: &[u8], at: usize) -> Option<i64> {
    Some(i64::from_be_bytes(b.get(at..at + 8)?.try_into().ok()?))
}

type TzifBlock = (Vec<(i64, usize)>, Vec<TzType>, usize);

/// Parse one TZif block. Returns `(transitions, types, bytes_consumed)`.
fn parse_tzif_block(b: &[u8], wide: bool) -> Option<TzifBlock> {
    if b.get(..4)? != b"TZif" {
        return None;
    }
    let isutcnt = be_u32(b, 20)? as usize;
    let isstdcnt = be_u32(b, 24)? as usize;
    let leapcnt = be_u32(b, 28)? as usize;
    let timecnt = be_u32(b, 32)? as usize;
    let typecnt = be_u32(b, 36)? as usize;
    let charcnt = be_u32(b, 40)? as usize;
    let mut at = 44usize;
    let tsz = if wide { 8 } else { 4 };
    let mut times = Vec::with_capacity(timecnt);
    for _ in 0..timecnt {
        let t = if wide {
            be_i64(b, at)?
        } else {
            be_i32(b, at)? as i64
        };
        times.push(t);
        at += tsz;
    }
    let idx = b.get(at..at + timecnt)?;
    at += timecnt;
    let mut types = Vec::with_capacity(typecnt);
    for _ in 0..typecnt {
        let offset_secs = be_i32(b, at)?;
        let is_dst = *b.get(at + 4)? != 0;
        types.push(TzType {
            offset_secs,
            is_dst,
        });
        at += 6;
    }
    at += charcnt;
    at += leapcnt * (tsz + 4);
    at += isstdcnt + isutcnt;
    if at > b.len() || types.is_empty() {
        return None;
    }
    let transitions = times
        .into_iter()
        .zip(idx.iter())
        .map(|(t, i)| (t, (*i as usize).min(types.len() - 1)))
        .collect();
    Some((transitions, types, at))
}

fn parse_tzif(name: &str, b: &[u8]) -> Option<TimeZone> {
    let version = *b.get(4)?;
    let (mut transitions, mut types, consumed) = parse_tzif_block(b, false)?;
    if version >= b'2' {
        // Second block carries 64-bit transition times; prefer it.
        if let Some((t2, ty2, _)) = parse_tzif_block(b.get(consumed..)?, true) {
            transitions = t2;
            types = ty2;
        }
    }
    Some(TimeZone {
        name: name.to_string(),
        transitions,
        types,
        footer: tzif_footer_rule(b),
    })
}

fn zoneinfo_dirs() -> Vec<std::path::PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(d) = std::env::var("TZDIR")
        && !d.is_empty()
    {
        dirs.push(d.into());
    }
    for d in [
        "/usr/share/zoneinfo",
        "/usr/share/lib/zoneinfo",
        "/etc/zoneinfo",
    ] {
        dirs.push(d.into());
    }
    dirs
}

/// Fixed-offset forms the oracle's `Intl` accepts (`UTC`, `GMT`,
/// `UTC+07`, `+07:00`) plus the pre-existing Rust spellings.
fn fixed_offset_minutes(name: &str) -> Option<i64> {
    let t = name.trim();
    if t.eq_ignore_ascii_case("UTC") || t.eq_ignore_ascii_case("GMT") || t.is_empty() {
        return Some(0);
    }
    let rest = t
        .strip_prefix("UTC")
        .or_else(|| t.strip_prefix("GMT"))
        .unwrap_or(t);
    let (sign, rest) = rest.split_at_checked(1)?;
    if sign != "+" && sign != "-" {
        return None;
    }
    let (h, m) = match rest.split_once(':') {
        Some((h, m)) => (h.parse::<i64>().ok()?, m.parse::<i64>().ok()?),
        None => (rest.parse::<i64>().ok()?, 0),
    };
    if h > 14 || m > 59 {
        return None;
    }
    let total = h * 60 + m;
    Some(if sign == "-" { -total } else { total })
}

impl TimeZone {
    pub fn utc() -> Self {
        Self::fixed("UTC", 0)
    }

    fn fixed(name: &str, offset_minutes: i64) -> Self {
        TimeZone {
            name: name.to_string(),
            transitions: Vec::new(),
            types: vec![TzType {
                offset_secs: (offset_minutes * 60) as i32,
                is_dst: false,
            }],
            footer: None,
        }
    }

    /// Resolve an IANA name / fixed offset / POSIX TZ rule string
    /// (`EST5EDT,M3.2.0,M11.1.0`, as `$TZ` may carry); `None` when
    /// invalid (oracle `isValidTimezone` → caller substitutes the
    /// local zone).
    pub fn resolve(name: &str) -> Option<Self> {
        Self::resolve_with_dirs(name, &zoneinfo_dirs())
    }

    /// [`Self::resolve`] against an explicit zoneinfo search path.
    /// Split out so tests can simulate a host with no system tzdata
    /// (Windows: empty / nonexistent dirs) and prove the embedded
    /// database alone resolves IANA names.
    fn resolve_with_dirs(name: &str, dirs: &[std::path::PathBuf]) -> Option<Self> {
        let name = name.trim();
        if let Some(mins) = fixed_offset_minutes(name) {
            return Some(Self::fixed(name, mins));
        }
        // IANA names only reach the fs when they cannot be traversal
        // / absolute paths. Anything else (commas, `<...>` names,
        // …) may still be a POSIX TZ rule string — handled below,
        // after the IANA lookup, so real zones that also parse as
        // POSIX (`EST5EDT`, `CST6CDT`, …) keep their IANA rules
        // instead of the POSIX default DST rules.
        let iana_shaped = !name.starts_with('/')
            && !name.contains("..")
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '_' | '-' | '+' | '.'));
        if iana_shaped {
            // System TZif first, embedded tzdb as fallback. System-first
            // preserves the existing unix behavior exactly and picks up
            // OS tzdata updates (governments change DST rules on shorter
            // notice than app releases) plus custom `$TZDIR` zones. The
            // embedded copy — raw TZif bytes, parsed by the same
            // `parse_tzif` + POSIX-footer path, version pinned in
            // Cargo.lock — guarantees IANA names still resolve where no
            // zoneinfo exists (Windows), instead of degrading to UTC.
            // Tradeoff accepted: on a host whose system data differs
            // from the embedded copy, behavior follows the system, as it
            // did before; cross-platform identity holds wherever the
            // system data is absent or current. Embedded lookup is
            // case-insensitive (like the oracle's `Intl`), so a
            // differently-cased name now resolves instead of falling
            // back to the local zone.
            for dir in dirs {
                if let Ok(bytes) = std::fs::read(dir.join(name))
                    && let Some(tz) = parse_tzif(name, &bytes)
                {
                    return Some(tz);
                }
            }
            if let Some(tz) = tzdb::raw_tz_by_name(name).and_then(|bytes| parse_tzif(name, bytes)) {
                return Some(tz);
            }
        }
        // POSIX TZ rule string (`$TZ=EST5EDT,M3.2.0,M11.1.0`):
        // previously fell through to `None`, so `local()` silently
        // substituted the OS zone / UTC. The rule governs every
        // instant (no transition table), via the same footer path
        // TZif files use past their last transition.
        PosixTz::parse(name).map(|rule| TimeZone {
            name: name.to_string(),
            transitions: Vec::new(),
            types: vec![TzType {
                offset_secs: rule.std_offset_secs,
                is_dst: false,
            }],
            footer: Some(rule),
        })
    }

    /// Oracle `getLocalTimezone()`: `$TZ` (IANA name, fixed offset,
    /// or POSIX rule string), else the OS local zone,
    /// else UTC. The OS lookup goes through `iana-time-zone`, which
    /// returns an IANA name on every platform — on Windows via WinRT
    /// `Calendar::GetTimeZone`, where `$TZ` is normally unset and
    /// `/etc/localtime` does not exist (the old code always landed
    /// on UTC there). The `/etc/localtime` symlink parse stays as a
    /// fallback for unix hosts where the crate lookup fails.
    pub fn local() -> Self {
        if let Ok(tz) = std::env::var("TZ") {
            let tz = tz.trim().trim_start_matches(':');
            if let Some(z) = Self::resolve(tz) {
                return z;
            }
        }
        if let Ok(name) = iana_time_zone::get_timezone()
            && let Some(z) = Self::resolve(&name)
        {
            return z;
        }
        if let Ok(target) = std::fs::read_link("/etc/localtime") {
            let s = target.to_string_lossy();
            if let Some(pos) = s.find("zoneinfo/")
                && let Some(z) = Self::resolve(&s[pos + "zoneinfo/".len()..])
            {
                return z;
            }
        }
        Self::utc()
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// UTC offset (seconds east) in effect at `utc_ms`.
    pub fn offset_secs_at(&self, utc_ms: i64) -> i64 {
        let secs = utc_ms.div_euclid(1000);
        // Past the last recorded transition the table is exhausted;
        // the POSIX footer rule governs (RFC 8536 §3.3).
        if let Some(footer) = &self.footer
            && self.transitions.last().is_none_or(|(t, _)| secs > *t)
        {
            return footer.offset_secs_at(secs);
        }
        let idx = match self.transitions.binary_search_by(|(t, _)| t.cmp(&secs)) {
            Ok(i) => Some(self.transitions[i].1),
            Err(0) => None,
            Err(i) => Some(self.transitions[i - 1].1),
        };
        let ty = match idx {
            Some(i) => &self.types[i],
            // Before the first transition: first standard-time type
            // (TZif reader guidance), else the first type.
            None => self
                .types
                .iter()
                .find(|t| !t.is_dst)
                .unwrap_or(&self.types[0]),
        };
        ty.offset_secs as i64
    }

    /// Zoned wall-clock parts for a UTC instant (`zonedParts`).
    pub fn parts_at(&self, utc_ms: i64) -> (i64, u32, u32, u32, u32, u32) {
        let local = utc_ms + self.offset_secs_at(utc_ms) * 1000;
        let days = local.div_euclid(DAY_MS);
        let rem = local.rem_euclid(DAY_MS);
        let (y, m, d) = civil_from_days(days);
        (
            y,
            m,
            d,
            (rem / HOUR_MS) as u32,
            ((rem % HOUR_MS) / 60_000) as u32,
            ((rem % 60_000) / 1000) as u32,
        )
    }

    /// Wall-clock time in this zone → UTC epoch ms
    /// (`zonedWallClockToUtcMs`, two-pass DST refinement).
    pub fn wall_clock_to_utc_ms(&self, y: i64, mo: u32, d: u32, h: u32, mi: u32) -> i64 {
        let naive = days_from_civil(y, mo, d) * DAY_MS + h as i64 * HOUR_MS + mi as i64 * 60_000;
        let offset = self.offset_secs_at(naive) * 1000;
        let candidate = naive - offset;
        let refined = self.offset_secs_at(candidate) * 1000;
        if refined == offset {
            candidate
        } else {
            naive - refined
        }
    }
}

// ---------------------------------------------------------------------------
// Anchored schedule (quotaPingSchedule.js)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct PingSchedule {
    pub anchor: String,
    pub anchor_hour: u32,
    pub anchor_minute: u32,
    pub timezone: TimeZone,
    pub window_hours: f64,
    pub slots_per_day: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PingSlot {
    pub key: String,
    pub index: usize,
    pub at_ms: i64,
}

/// `parseAnchor`: `H:MM` / `HH:MM`, hour ≤ 23, minute ≤ 59.
pub fn parse_anchor(anchor: &str) -> Option<(u32, u32)> {
    let (h, m) = anchor.trim().split_once(':')?;
    if h.is_empty() || h.len() > 2 || m.len() != 2 {
        return None;
    }
    if !h.bytes().all(|b| b.is_ascii_digit()) || !m.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let (h, m): (u32, u32) = (h.parse().ok()?, m.parse().ok()?);
    if h > 23 || m > 59 {
        return None;
    }
    Some((h, m))
}

pub fn max_slots_per_day(window_hours: f64) -> usize {
    ((24.0 / window_hours).floor() as i64).max(1) as usize
}

fn clamp_number(v: Option<&Value>, fallback: f64, min: f64, max: f64) -> f64 {
    let parsed = match v {
        Some(Value::Number(n)) => n.as_f64(),
        Some(Value::String(s)) => s.trim().parse::<f64>().ok(),
        Some(Value::Bool(b)) => Some(if *b { 1.0 } else { 0.0 }),
        _ => None,
    };
    match parsed {
        Some(p) if p.is_finite() => p.clamp(min, max),
        _ => fallback,
    }
}

/// `normalizePingSchedule`: fully-defaulted schedule or `None` when
/// absent/disabled. Invalid timezone → local zone (oracle), invalid
/// anchor → `09:30`.
pub fn normalize_ping_schedule(raw: &Value) -> Option<PingSchedule> {
    if raw.get("enabled").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    let (anchor_hour, anchor_minute) = raw
        .get("anchor")
        .and_then(Value::as_str)
        .and_then(parse_anchor)
        .unwrap_or((9, 30));
    let timezone = raw
        .get("timezone")
        .and_then(Value::as_str)
        .and_then(TimeZone::resolve)
        .unwrap_or_else(TimeZone::local);
    let window_hours = clamp_number(raw.get("windowHours"), 5.0, 0.5, 24.0);
    let slots_per_day = clamp_number(
        raw.get("slotsPerDay"),
        3.0,
        1.0,
        max_slots_per_day(window_hours) as f64,
    )
    .round() as usize;
    Some(PingSchedule {
        anchor: format!("{anchor_hour:02}:{anchor_minute:02}"),
        anchor_hour,
        anchor_minute,
        timezone,
        window_hours,
        slots_per_day: slots_per_day.max(1),
    })
}

fn slots_for_anchor_day(schedule: &PingSchedule, anchor_day_ms: i64) -> Vec<PingSlot> {
    let (y, mo, d, ..) = schedule.timezone.parts_at(anchor_day_ms);
    let first_at = schedule.timezone.wall_clock_to_utc_ms(
        y,
        mo,
        d,
        schedule.anchor_hour,
        schedule.anchor_minute,
    );
    (0..schedule.slots_per_day)
        .map(|index| PingSlot {
            key: format!("{y:04}-{mo:02}-{d:02}#{index}"),
            index,
            at_ms: first_at + (index as f64 * schedule.window_hours * HOUR_MS as f64) as i64,
        })
        .collect()
}

/// `getScheduleSlots`: yesterday + today + tomorrow anchor days, sorted.
pub fn schedule_slots(schedule: &PingSchedule, now_ms: i64) -> Vec<PingSlot> {
    let mut slots = Vec::new();
    for delta in [-DAY_MS, 0, DAY_MS] {
        slots.extend(slots_for_anchor_day(schedule, now_ms + delta));
    }
    slots.sort_by_key(|s| s.at_ms);
    slots
}

/// `getDuePingSlot`: most recent slot due within the grace window.
pub fn due_ping_slot(schedule: &PingSchedule, now_ms: i64, grace_ms: i64) -> Option<PingSlot> {
    schedule_slots(schedule, now_ms)
        .into_iter()
        .rev()
        .find(|s| s.at_ms <= now_ms && now_ms - s.at_ms <= grace_ms)
}

/// `getNextPingSlot`.
pub fn next_ping_slot(schedule: &PingSchedule, now_ms: i64) -> Option<PingSlot> {
    schedule_slots(schedule, now_ms)
        .into_iter()
        .find(|s| s.at_ms > now_ms)
}

/// `getScheduleSlotLabels`: `"09:30" → "14:30" → …` wall-clock labels.
pub fn schedule_slot_labels(schedule: &PingSchedule) -> Vec<String> {
    let start = schedule.anchor_hour as i64 * 60 + schedule.anchor_minute as i64;
    (0..schedule.slots_per_day)
        .map(|i| {
            let total = (start as f64 + i as f64 * schedule.window_hours * 60.0).round() as i64;
            let total = total.rem_euclid(1440);
            format!("{:02}:{:02}", total / 60, total % 60)
        })
        .collect()
}

/// The quota window containing `now_ms` under this schedule: the most
/// recent slot at/before now opens the window, `windowHours` later it
/// resets. `None` before the first known slot (overnight gap before
/// today's anchor when yesterday's last window already closed is
/// reported as the *next* window via [`next_ping_slot`]).
pub fn quota_window_at(schedule: &PingSchedule, now_ms: i64) -> Option<(PingSlot, i64)> {
    let window_ms = (schedule.window_hours * HOUR_MS as f64) as i64;
    schedule_slots(schedule, now_ms)
        .into_iter()
        .rev()
        .find(|s| s.at_ms <= now_ms && now_ms < s.at_ms + window_ms)
        .map(|s| {
            let reset = s.at_ms + window_ms;
            (s, reset)
        })
}

/// Next daily reset at the anchor wall-clock time in `tz`
/// (timezone-aware quota reset): strictly after `now_ms`.
pub fn next_daily_reset_ms(tz: &TimeZone, anchor: &str, now_ms: i64) -> Option<i64> {
    let (h, mi) = parse_anchor(anchor)?;
    for delta in [0, DAY_MS] {
        let (y, mo, d, ..) = tz.parts_at(now_ms + delta);
        let at = tz.wall_clock_to_utc_ms(y, mo, d, h, mi);
        if at > now_ms {
            return Some(at);
        }
    }
    None
}

/// Timezone-aware `parseResetTime`: numbers / numeric strings are
/// epoch s-or-ms (oracle); ISO strings with an explicit offset/`Z`
/// parse absolutely; *naive* ISO strings (`2026-01-01T09:30:00`,
/// date-only) are wall-clock in `tz` — JS `new Date(str)` reads them
/// in the local zone, which the previous Rust port treated as UTC.
/// Returns epoch ms.
pub fn parse_reset_time_in_tz(v: &Value, tz: &TimeZone) -> Option<i64> {
    match v {
        Value::Number(n) => {
            let x = n.as_f64()?;
            if !x.is_finite() || x == 0.0 {
                return None;
            }
            Some(if x < 1e12 {
                (x * 1000.0) as i64
            } else {
                x as i64
            })
        }
        Value::String(s) => {
            let s = s.trim();
            if s.is_empty() {
                return None;
            }
            if s.bytes().all(|b| b.is_ascii_digit()) {
                let x: f64 = s.parse().ok()?;
                return Some(if x < 1e12 {
                    (x * 1000.0) as i64
                } else {
                    x as i64
                });
            }
            parse_iso_in_tz(s, tz)
        }
        _ => None,
    }
}

fn parse_iso_in_tz(s: &str, tz: &TimeZone) -> Option<i64> {
    // Date-only: JS parses as UTC midnight (spec), not local.
    let bytes = s.as_bytes();
    let num = |a: usize, b: usize| -> Option<i64> { s.get(a..b)?.parse().ok() };
    if s.len() == 10 && bytes.get(4) == Some(&b'-') && bytes.get(7) == Some(&b'-') {
        let (y, mo, d) = (num(0, 4)?, num(5, 7)? as u32, num(8, 10)? as u32);
        return Some(days_from_civil(y, mo, d) * DAY_MS);
    }
    if s.len() < 16 || bytes.get(10) != Some(&b'T') && bytes.get(10) != Some(&b' ') {
        return None;
    }
    let (y, mo, d) = (num(0, 4)?, num(5, 7)? as u32, num(8, 10)? as u32);
    let (h, mi) = (num(11, 13)? as u32, num(14, 16)? as u32);
    let mut idx = 16;
    let mut sec = 0i64;
    let mut ms = 0i64;
    if bytes.get(idx) == Some(&b':') {
        sec = num(idx + 1, idx + 3)?;
        idx += 3;
        if bytes.get(idx) == Some(&b'.') {
            let start = idx + 1;
            let mut end = start;
            while bytes.get(end).is_some_and(|b| b.is_ascii_digit()) {
                end += 1;
            }
            let frac = s.get(start..end)?;
            ms = format!("{frac:0<3}").get(..3)?.parse().ok()?;
            idx = end;
        }
    }
    let naive = days_from_civil(y, mo, d) * DAY_MS
        + h as i64 * HOUR_MS
        + mi as i64 * 60_000
        + sec * 1000
        + ms;
    let rest = s.get(idx..).unwrap_or("");
    if rest.is_empty() {
        // Naive wall-clock in tz (with second/ms preserved).
        let base = tz.wall_clock_to_utc_ms(y, mo, d, h, mi);
        return Some(base + sec * 1000 + ms);
    }
    if rest == "Z" || rest == "z" {
        return Some(naive);
    }
    // ±HH:MM / ±HHMM / ±HH
    let (sign, digits) = rest.split_at_checked(1)?;
    if sign != "+" && sign != "-" {
        return None;
    }
    let digits: String = digits.chars().filter(|c| *c != ':').collect();
    if digits.len() != 2 && digits.len() != 4 {
        return None;
    }
    let oh: i64 = digits[..2].parse().ok()?;
    let om: i64 = if digits.len() == 4 {
        digits[2..].parse().ok()?
    } else {
        0
    };
    let off = (oh * 60 + om) * 60_000;
    Some(if sign == "+" {
        naive - off
    } else {
        naive + off
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // 2026-01-15T12:00:00Z
    const WINTER: i64 = 1_768_478_400_000;
    // 2026-07-15T12:00:00Z
    const SUMMER: i64 = 1_784_116_800_000;

    fn sched(tz: &str) -> PingSchedule {
        normalize_ping_schedule(&json!({
            "enabled": true, "anchor": "09:30", "timezone": tz,
            "windowHours": 5, "slotsPerDay": 3,
        }))
        .expect("schedule")
    }

    #[test]
    fn iana_offsets_track_dst() {
        let ny = TimeZone::resolve("America/New_York").expect("tzdata present");
        assert_eq!(ny.offset_secs_at(WINTER), -5 * 3600); // EST
        assert_eq!(ny.offset_secs_at(SUMMER), -4 * 3600); // EDT
        let hcm = TimeZone::resolve("Asia/Ho_Chi_Minh").expect("tzdata");
        assert_eq!(hcm.offset_secs_at(WINTER), 7 * 3600);
        assert_eq!(hcm.offset_secs_at(SUMMER), 7 * 3600);
        assert!(TimeZone::resolve("Not/AZone").is_none());
        assert!(TimeZone::resolve("../etc/passwd").is_none());
        assert_eq!(
            TimeZone::resolve("UTC+07:00")
                .unwrap()
                .offset_secs_at(WINTER),
            7 * 3600
        );
    }

    #[test]
    fn posix_tz_rule_string_resolves() {
        // `$TZ=EST5EDT,M3.2.0,M11.1.0` (POSIX rule, not an IANA
        // name): previously `resolve` returned `None` and `local()`
        // fell through to the OS zone / UTC.
        let tz = TimeZone::resolve("EST5EDT,M3.2.0,M11.1.0").expect("POSIX rule");
        assert_eq!(tz.name(), "EST5EDT,M3.2.0,M11.1.0");
        assert_eq!(tz.offset_secs_at(WINTER), -5 * 3600); // EST
        assert_eq!(tz.offset_secs_at(SUMMER), -4 * 3600); // EDT
        // Wall-clock conversion round-trips under the rule.
        let at = tz.wall_clock_to_utc_ms(2026, 7, 15, 9, 30);
        assert_eq!(tz.parts_at(at), (2026, 7, 15, 9, 30, 0));
        // Fixed POSIX form and southern-hemisphere rule.
        assert_eq!(
            TimeZone::resolve("JST-9").unwrap().offset_secs_at(WINTER),
            9 * 3600
        );
        let nz = TimeZone::resolve("NZST-12NZDT,M9.5.0,M4.1.0/3").unwrap();
        assert_eq!(nz.offset_secs_at(WINTER), 13 * 3600); // Jan: NZDT
        assert_eq!(nz.offset_secs_at(SUMMER), 12 * 3600); // Jul: NZST
        // Malformed rules stay invalid.
        assert!(TimeZone::resolve("EST5EDT,M3.2.0").is_none());
        assert!(TimeZone::resolve("EST5EDT,foo,bar").is_none());
        // A bare IANA name that also parses as POSIX keeps IANA
        // rules: EST5EDT zone DST starts 2026-03-08, while the
        // POSIX no-rule default would start in April — so
        // 2026-03-15 is already EDT (-4) only via IANA.
        let mar15 = days_from_civil(2026, 3, 15) * DAY_MS + 12 * HOUR_MS;
        assert_eq!(
            TimeZone::resolve("EST5EDT").unwrap().offset_secs_at(mar15),
            -4 * 3600
        );
    }

    #[test]
    fn footer_rule_governs_past_last_transition() {
        // 2045 is past every recorded TZif transition (~2037); the
        // POSIX footer (EST5EDT,M3.2.0,M11.1.0) must keep DST alive
        // instead of freezing at the final recorded offset.
        let ny = TimeZone::resolve("America/New_York").expect("tzdata present");
        assert!(ny.footer.is_some(), "NY TZif carries a footer");
        let winter_2045 = days_from_civil(2045, 1, 15) * DAY_MS + 12 * HOUR_MS;
        let summer_2045 = days_from_civil(2045, 7, 15) * DAY_MS + 12 * HOUR_MS;
        assert_eq!(ny.offset_secs_at(winter_2045), -5 * 3600); // EST
        assert_eq!(ny.offset_secs_at(summer_2045), -4 * 3600); // EDT
        // Wall-clock conversion round-trips in the footer era too.
        let at = ny.wall_clock_to_utc_ms(2045, 7, 15, 9, 30);
        assert_eq!(ny.parts_at(at), (2045, 7, 15, 9, 30, 0));
        // Fixed offsets have no footer and never shift.
        let fixed = TimeZone::resolve("UTC+07:00").unwrap();
        assert!(fixed.footer.is_none());
        assert_eq!(fixed.offset_secs_at(summer_2045), 7 * 3600);
    }

    #[test]
    fn embedded_tzdata_resolves_without_zoneinfo_dirs() {
        // Simulate Windows: no zoneinfo dirs at all (and a bogus
        // `$TZDIR`-style entry). IANA names must resolve from the
        // embedded tzdb alone, with DST, aliases, and sub-hour
        // offsets intact — previously this returned `None` and the
        // schedule silently fell back to the local zone / UTC.
        let no_dirs: &[std::path::PathBuf] = &[];
        let bogus = [std::path::PathBuf::from("/nonexistent/zoneinfo")];
        for dirs in [no_dirs, &bogus[..]] {
            let ny = TimeZone::resolve_with_dirs("America/New_York", dirs)
                .expect("embedded America/New_York");
            assert_eq!(ny.offset_secs_at(WINTER), -5 * 3600); // EST
            assert_eq!(ny.offset_secs_at(SUMMER), -4 * 3600); // EDT
            let hcm = TimeZone::resolve_with_dirs("Asia/Ho_Chi_Minh", dirs)
                .expect("embedded Asia/Ho_Chi_Minh");
            assert_eq!(hcm.offset_secs_at(WINTER), 7 * 3600);
            assert_eq!(hcm.offset_secs_at(SUMMER), 7 * 3600);
            // Aliases / backward links are in the embedded data.
            assert_eq!(
                TimeZone::resolve_with_dirs("Asia/Saigon", dirs)
                    .expect("embedded alias")
                    .offset_secs_at(WINTER),
                7 * 3600
            );
            assert_eq!(
                TimeZone::resolve_with_dirs("US/Eastern", dirs)
                    .expect("embedded alias")
                    .offset_secs_at(SUMMER),
                -4 * 3600
            );
            // Sub-hour offsets: Kathmandu +05:45, Lord Howe DST is
            // a 30-minute shift (+11:00 summer / +10:30 winter).
            assert_eq!(
                TimeZone::resolve_with_dirs("Asia/Kathmandu", dirs)
                    .unwrap()
                    .offset_secs_at(WINTER),
                5 * 3600 + 45 * 60
            );
            let lh = TimeZone::resolve_with_dirs("Australia/Lord_Howe", dirs).unwrap();
            assert_eq!(lh.offset_secs_at(WINTER), 11 * 3600);
            assert_eq!(lh.offset_secs_at(SUMMER), 10 * 3600 + 30 * 60);
            // Invalid names stay invalid; traversal stays rejected.
            assert!(TimeZone::resolve_with_dirs("Not/AZone", dirs).is_none());
            assert!(TimeZone::resolve_with_dirs("../etc/passwd", dirs).is_none());
        }
    }

    #[test]
    fn embedded_footer_governs_past_last_transition() {
        // Embedded raw TZif carries the same POSIX footer as the
        // system files, so the footer path (not a frozen final
        // offset) governs 2040+ even with no zoneinfo dirs. The
        // embedded transition table ends well before 2040, so this
        // only passes if `tzif_footer_rule` parsed the embedded
        // footer (`EST5EDT,M3.2.0,M11.1.0` for New York).
        let ny = TimeZone::resolve_with_dirs("America/New_York", &[]).unwrap();
        assert!(ny.footer.is_some(), "embedded NY TZif carries a footer");
        for year in [2040, 2045, 2100] {
            let winter = days_from_civil(year, 1, 15) * DAY_MS + 12 * HOUR_MS;
            let summer = days_from_civil(year, 7, 15) * DAY_MS + 12 * HOUR_MS;
            assert_eq!(ny.offset_secs_at(winter), -5 * 3600, "{year} EST");
            assert_eq!(ny.offset_secs_at(summer), -4 * 3600, "{year} EDT");
        }
        let at = ny.wall_clock_to_utc_ms(2040, 7, 15, 9, 30);
        assert_eq!(ny.parts_at(at), (2040, 7, 15, 9, 30, 0));
    }

    #[test]
    fn system_zoneinfo_wins_over_embedded() {
        // Design decision: system TZif has priority (OS tzdata
        // updates / custom `$TZDIR`), embedded is fallback only.
        // Prove it with a zoneinfo dir whose `America/New_York`
        // file actually holds Ho Chi Minh data (+07 year-round).
        let dir =
            std::env::temp_dir().join(format!("openproxy-tz-priority-{}", std::process::id()));
        let zone_dir = dir.join("America");
        std::fs::create_dir_all(&zone_dir).unwrap();
        std::fs::write(
            zone_dir.join("New_York"),
            tzdb::raw_tz_by_name("Asia/Ho_Chi_Minh").unwrap(),
        )
        .unwrap();
        let tz = TimeZone::resolve_with_dirs("America/New_York", std::slice::from_ref(&dir))
            .expect("system file resolves");
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(tz.offset_secs_at(WINTER), 7 * 3600);
        assert_eq!(tz.offset_secs_at(SUMMER), 7 * 3600);
    }

    #[test]
    fn local_zone_resolves() {
        // Whatever the host zone is (incl. Windows, via
        // iana-time-zone), `local()` yields a usable zone.
        let local = TimeZone::local();
        assert!(!local.name().is_empty());
        let off = local.offset_secs_at(WINTER);
        assert!((-14 * 3600..=14 * 3600).contains(&off), "offset {off}");
    }

    #[test]
    fn anchored_slots_are_wall_clock_in_zone() {
        // 09:30 in New York winter = 14:30Z; summer = 13:30Z.
        let s = sched("America/New_York");
        let slots = schedule_slots(&s, WINTER);
        let today: Vec<_> = slots.iter().filter(|x| x.key == "2026-01-15#0").collect();
        assert_eq!(today.len(), 1);
        assert_eq!(today[0].at_ms, WINTER + 2 * HOUR_MS + 30 * 60_000); // 14:30Z
        let slots = schedule_slots(&s, SUMMER);
        let today: Vec<_> = slots.iter().filter(|x| x.key == "2026-07-15#0").collect();
        assert_eq!(today[0].at_ms, SUMMER + HOUR_MS + 30 * 60_000); // 13:30Z
        assert_eq!(schedule_slot_labels(&s), ["09:30", "14:30", "19:30"]);
    }

    #[test]
    fn due_and_next_slot_with_injected_clock() {
        let s = sched("Asia/Ho_Chi_Minh"); // 09:30 ICT = 02:30Z
        let slot0 = WINTER - 9 * HOUR_MS - 30 * 60_000; // 2026-01-15T02:30Z
        // 10 minutes after slot 0: due, inside grace.
        let due = due_ping_slot(&s, slot0 + 10 * 60_000, SLOT_GRACE_MS).expect("due");
        assert_eq!(due.key, "2026-01-15#0");
        // 31 minutes after: stale, no longer due.
        assert!(due_ping_slot(&s, slot0 + 31 * 60_000, SLOT_GRACE_MS).is_none());
        // Next slot is +5h.
        let next = next_ping_slot(&s, slot0 + 10 * 60_000).expect("next");
        assert_eq!(next.at_ms, slot0 + 5 * HOUR_MS);
        assert_eq!(next.key, "2026-01-15#1");
        // Quota window containing now resets at slot0+5h.
        let (win, reset) = quota_window_at(&s, slot0 + HOUR_MS).expect("window");
        assert_eq!(win.key, "2026-01-15#0");
        assert_eq!(reset, slot0 + 5 * HOUR_MS);
    }

    #[test]
    fn dst_spring_forward_anchor() {
        // 2026-03-08: US spring forward 02:00 -> 03:00. 09:30 EDT = 13:30Z.
        let ny = TimeZone::resolve("America/New_York").unwrap();
        let at = ny.wall_clock_to_utc_ms(2026, 3, 8, 9, 30);
        let (y, mo, d, h, mi, _) = ny.parts_at(at);
        assert_eq!((y, mo, d, h, mi), (2026, 3, 8, 9, 30));
        assert_eq!(ny.offset_secs_at(at), -4 * 3600);
        // Day before is still EST: 09:30 = 14:30Z, 25h earlier in UTC
        // terms the gap between anchors is 23h.
        let prev = ny.wall_clock_to_utc_ms(2026, 3, 7, 9, 30);
        assert_eq!(at - prev, 23 * HOUR_MS);
        // Fall back 2026-11-01: anchors 25h apart.
        let a = ny.wall_clock_to_utc_ms(2026, 10, 31, 9, 30);
        let b = ny.wall_clock_to_utc_ms(2026, 11, 1, 9, 30);
        assert_eq!(b - a, 25 * HOUR_MS);
    }

    #[test]
    fn normalize_defaults_and_clamps() {
        assert!(normalize_ping_schedule(&json!({"enabled": false})).is_none());
        assert!(normalize_ping_schedule(&json!({})).is_none());
        let s = normalize_ping_schedule(&json!({
            "enabled": true, "anchor": "bogus", "timezone": "UTC",
            "windowHours": 100, "slotsPerDay": 99,
        }))
        .unwrap();
        assert_eq!(s.anchor, "09:30");
        assert_eq!(s.window_hours, 24.0);
        assert_eq!(s.slots_per_day, 1);
        assert_eq!(parse_anchor("9:05"), Some((9, 5)));
        assert_eq!(parse_anchor("24:00"), None);
    }

    #[test]
    fn reset_time_naive_is_wall_clock_in_tz() {
        let ny = TimeZone::resolve("America/New_York").unwrap();
        // Naive 09:30 winter NY = 14:30Z.
        let ms = parse_reset_time_in_tz(&json!("2026-01-15T09:30:00"), &ny).unwrap();
        assert_eq!(ms, WINTER + 2 * HOUR_MS + 30 * 60_000);
        // Explicit Z / offset parse absolutely regardless of tz.
        assert_eq!(
            parse_reset_time_in_tz(&json!("2026-01-15T12:00:00Z"), &ny),
            Some(WINTER)
        );
        assert_eq!(
            parse_reset_time_in_tz(&json!("2026-01-15T19:00:00+07:00"), &ny),
            Some(WINTER)
        );
        // Epoch seconds vs ms, numeric string.
        assert_eq!(
            parse_reset_time_in_tz(&json!(1_768_478_400i64), &ny),
            Some(WINTER)
        );
        assert_eq!(
            parse_reset_time_in_tz(&json!("1768478400000"), &ny),
            Some(WINTER)
        );
        assert_eq!(parse_reset_time_in_tz(&json!(null), &ny), None);
        // Next daily reset after winter noon UTC is tomorrow 09:30 NY
        // (today's 14:30Z is still ahead -> today).
        assert_eq!(
            next_daily_reset_ms(&ny, "09:30", WINTER),
            Some(WINTER + 2 * HOUR_MS + 30 * 60_000)
        );
    }
}
