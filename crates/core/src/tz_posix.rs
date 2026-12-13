#![forbid(unsafe_code)]

//! POSIX TZ footer rule expansion for TZif files (RFC 8536 §3.3).
//!
//! TZif transition tables in current tzdata end around 2037; instants
//! past the last recorded transition must be evaluated from the POSIX
//! TZ string in the file footer (e.g. `EST5EDT,M3.2.0,M11.1.0` for
//! America/New_York), not frozen at the final recorded offset —
//! otherwise quota schedules stop tracking DST after ~2037 (winter
//! slots an hour off every year, forever).
//!
//! This module is the reusable core: [`extract_tzif_footer`] pulls the
//! footer out of raw TZif bytes, [`PosixTz::parse`] parses the rule,
//! and [`PosixTz::offset_secs_at`] / [`PosixTz::transitions_for_year`]
//! expand it for any year (northern and southern hemisphere,
//! `Mm.w.d` / `Jn` / `n` day rules, `/time` with `s`/`u`/`g`/`z`
//! suffixes, negative and >24h transition times, `<...>` zone names,
//! half/three-quarter-hour offsets, negative DST).
//!
//! Wiring seam for `crates/usage/src/quota_schedule.rs` (not owned by
//! the round-5 D worker): store `footer: Option<PosixTz>` on
//! `TimeZone` (parsed in `parse_tzif` via [`extract_tzif_footer`]),
//! add `openproxy-core = { path = "../core" }` to
//! `crates/usage/Cargo.toml` (no cycle: core does not depend on
//! usage), and in `offset_secs_at`, when `secs` is past the last
//! recorded transition and a footer exists, return
//! `footer.offset_secs_at(secs)`.

/// One DST transition rule day.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RuleDay {
    /// `Mm.w.d`: month 1-12, week 1-5 (5 = last), weekday 0=Sunday.
    MonthWeekDay { month: u32, week: u32, weekday: u32 },
    /// `Jn`: 1-365, Feb 29 is never counted (J60 is always Mar 1).
    JulianNoLeap(u32),
    /// `n`: 0-365 zero-based day of year, leap day counted.
    DayOfYear(u32),
}

/// A transition rule: day plus local time-of-day in seconds (may be
/// negative or >= 86400) and the clock the time is expressed in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TransitionRule {
    pub day: RuleDay,
    /// Seconds from local midnight (POSIX allows -167h..=167h).
    pub time_secs: i64,
    /// `s` suffix: standard time; `u`/`g`/`z`: UTC; default wall
    /// clock in effect before the transition.
    pub basis: TimeBasis,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimeBasis {
    Wall,
    Standard,
    Utc,
}

/// A parsed POSIX TZ string.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PosixTz {
    pub std_name: String,
    /// Seconds east of UTC for standard time.
    pub std_offset_secs: i32,
    pub dst_name: Option<String>,
    /// Seconds east of UTC for DST (defaults to std + 1h).
    pub dst_offset_secs: i32,
    pub start: Option<TransitionRule>,
    pub end: Option<TransitionRule>,
}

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

fn is_leap(y: i64) -> bool {
    (y % 4 == 0 && y % 100 != 0) || y % 400 == 0
}

fn days_in_month(y: i64, m: u32) -> u32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap(y) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

/// Weekday of an epoch day, 0 = Sunday (1970-01-01 was Thursday).
fn weekday_of(days: i64) -> u32 {
    (days + 4).rem_euclid(7) as u32
}

struct Parser<'a> {
    b: &'a [u8],
    at: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<u8> {
        self.b.get(self.at).copied()
    }
    fn eat(&mut self, c: u8) -> bool {
        if self.peek() == Some(c) {
            self.at += 1;
            true
        } else {
            false
        }
    }
    /// Zone name: `<...>` (alphanumerics, `+`, `-`) or >= 3 letters.
    fn name(&mut self) -> Option<String> {
        if self.eat(b'<') {
            let start = self.at;
            while let Some(c) = self.peek() {
                if c == b'>' {
                    break;
                }
                if !(c.is_ascii_alphanumeric() || c == b'+' || c == b'-') {
                    return None;
                }
                self.at += 1;
            }
            if self.at == start || !self.eat(b'>') {
                return None;
            }
            return std::str::from_utf8(&self.b[start..self.at - 1])
                .ok()
                .map(str::to_string);
        }
        let start = self.at;
        while self.peek().is_some_and(|c| c.is_ascii_alphabetic()) {
            self.at += 1;
        }
        if self.at - start < 3 {
            return None;
        }
        std::str::from_utf8(&self.b[start..self.at])
            .ok()
            .map(str::to_string)
    }
    fn uint(&mut self) -> Option<i64> {
        let start = self.at;
        let mut v: i64 = 0;
        while let Some(c) = self.peek() {
            if !c.is_ascii_digit() {
                break;
            }
            v = v.checked_mul(10)?.checked_add((c - b'0') as i64)?;
            self.at += 1;
        }
        (self.at > start).then_some(v)
    }
    /// `hh[:mm[:ss]]` with optional sign; returns signed seconds.
    /// `max_hours` bounds the hour field (24 for offsets, 167 for
    /// transition times per POSIX).
    fn hms(&mut self, max_hours: i64) -> Option<i64> {
        let neg = if self.eat(b'-') {
            true
        } else {
            self.eat(b'+');
            false
        };
        let h = self.uint()?;
        if h > max_hours {
            return None;
        }
        let mut secs = h * 3600;
        if self.eat(b':') {
            let m = self.uint()?;
            if m > 59 {
                return None;
            }
            secs += m * 60;
            if self.eat(b':') {
                let s = self.uint()?;
                if s > 59 {
                    return None;
                }
                secs += s;
            }
        }
        Some(if neg { -secs } else { secs })
    }
    /// POSIX offset: value added to local time to get UTC, so the
    /// east-of-UTC offset is its negation (`EST5` -> -5h).
    fn offset(&mut self) -> Option<i32> {
        let v = self.hms(24)?;
        i32::try_from(-v).ok()
    }
    fn rule(&mut self) -> Option<TransitionRule> {
        let day = if self.eat(b'M') {
            let month = u32::try_from(self.uint()?).ok()?;
            if !self.eat(b'.') {
                return None;
            }
            let week = u32::try_from(self.uint()?).ok()?;
            if !self.eat(b'.') {
                return None;
            }
            let weekday = u32::try_from(self.uint()?).ok()?;
            if !(1..=12).contains(&month) || !(1..=5).contains(&week) || weekday > 6 {
                return None;
            }
            RuleDay::MonthWeekDay {
                month,
                week,
                weekday,
            }
        } else if self.eat(b'J') {
            let n = u32::try_from(self.uint()?).ok()?;
            if !(1..=365).contains(&n) {
                return None;
            }
            RuleDay::JulianNoLeap(n)
        } else {
            let n = u32::try_from(self.uint()?).ok()?;
            if n > 365 {
                return None;
            }
            RuleDay::DayOfYear(n)
        };
        let mut time_secs = 2 * 3600;
        let mut basis = TimeBasis::Wall;
        if self.eat(b'/') {
            time_secs = self.hms(167)?;
            basis = match self.peek() {
                Some(b's') => {
                    self.at += 1;
                    TimeBasis::Standard
                }
                Some(b'u') | Some(b'g') | Some(b'z') => {
                    self.at += 1;
                    TimeBasis::Utc
                }
                _ => TimeBasis::Wall,
            };
        }
        Some(TransitionRule {
            day,
            time_secs,
            basis,
        })
    }
}

impl PosixTz {
    /// Parse a POSIX TZ string (`EST5EDT,M3.2.0,M11.1.0`,
    /// `CET-1CEST,M3.5.0,M10.5.0/3`, `<+0545>-5:45`, `JST-9`, …).
    /// A DST name without rules gets the POSIX default US rules
    /// (first Sunday of April / last Sunday of October, 02:00) only
    /// when the string omits the comma part entirely, matching
    /// tzcode; explicit-but-malformed rules are rejected.
    pub fn parse(s: &str) -> Option<Self> {
        let s = s.trim();
        if s.is_empty() {
            return None;
        }
        let mut p = Parser {
            b: s.as_bytes(),
            at: 0,
        };
        let std_name = p.name()?;
        let std_offset_secs = p.offset()?;
        if p.at == p.b.len() {
            return Some(Self {
                std_name,
                std_offset_secs,
                dst_name: None,
                dst_offset_secs: std_offset_secs,
                start: None,
                end: None,
            });
        }
        let dst_name = p.name()?;
        // Optional explicit DST offset; absent means std + 1h.
        let dst_offset_secs = match p.peek() {
            Some(c) if c.is_ascii_digit() || c == b'+' || c == b'-' => p.offset()?,
            _ => std_offset_secs + 3600,
        };
        let (start, end) = if p.at == p.b.len() {
            // tzcode default rules when DST named but no rule given.
            let def = |month| TransitionRule {
                day: RuleDay::MonthWeekDay {
                    month,
                    week: if month == 4 { 1 } else { 5 },
                    weekday: 0,
                },
                time_secs: 2 * 3600,
                basis: TimeBasis::Wall,
            };
            (Some(def(4)), Some(def(10)))
        } else {
            if !p.eat(b',') {
                return None;
            }
            let start = p.rule()?;
            if !p.eat(b',') {
                return None;
            }
            let end = p.rule()?;
            (Some(start), Some(end))
        };
        if p.at != p.b.len() {
            return None;
        }
        Some(Self {
            std_name,
            std_offset_secs,
            dst_name: Some(dst_name),
            dst_offset_secs,
            start,
            end,
        })
    }

    pub fn has_dst(&self) -> bool {
        self.dst_name.is_some() && self.start.is_some() && self.end.is_some()
    }

    /// Epoch day on which `rule` falls in `year`.
    fn rule_day(&self, rule: &TransitionRule, year: i64) -> i64 {
        match rule.day {
            RuleDay::MonthWeekDay {
                month,
                week,
                weekday,
            } => {
                let first = days_from_civil(year, month, 1);
                let delta = (weekday as i64 - weekday_of(first) as i64).rem_euclid(7);
                let mut day = first + delta + (week as i64 - 1) * 7;
                if day >= first + days_in_month(year, month) as i64 {
                    day -= 7; // week 5 = last occurrence
                }
                day
            }
            RuleDay::JulianNoLeap(n) => {
                // J59 = Feb 28, J60 = Mar 1 even in leap years.
                let mut ordinal = n as i64 - 1;
                if is_leap(year) && n >= 60 {
                    ordinal += 1;
                }
                days_from_civil(year, 1, 1) + ordinal
            }
            RuleDay::DayOfYear(n) => days_from_civil(year, 1, 1) + n as i64,
        }
    }

    /// UTC epoch seconds of one transition in `year`. `is_start`
    /// selects the offset in effect *before* the transition for the
    /// wall-clock basis (standard before DST starts, DST before it
    /// ends).
    fn transition_utc(&self, rule: &TransitionRule, year: i64, is_start: bool) -> i64 {
        let naive = self.rule_day(rule, year) * 86_400 + rule.time_secs;
        let basis_offset = match rule.basis {
            TimeBasis::Utc => 0,
            TimeBasis::Standard => self.std_offset_secs as i64,
            TimeBasis::Wall => {
                if is_start {
                    self.std_offset_secs as i64
                } else {
                    self.dst_offset_secs as i64
                }
            }
        };
        naive - basis_offset
    }

    /// The year's two transitions as `(utc_secs, is_dst_after,
    /// offset_after_secs)`, sorted ascending. Empty for fixed zones.
    pub fn transitions_for_year(&self, year: i64) -> Vec<(i64, bool, i32)> {
        let (Some(start), Some(end)) = (self.start, self.end) else {
            return Vec::new();
        };
        if !self.has_dst() {
            return Vec::new();
        }
        let mut v = vec![
            (
                self.transition_utc(&start, year, true),
                true,
                self.dst_offset_secs,
            ),
            (
                self.transition_utc(&end, year, false),
                false,
                self.std_offset_secs,
            ),
        ];
        v.sort_by_key(|t| t.0);
        v
    }

    /// `(offset_secs_east, is_dst)` in effect at UTC epoch seconds.
    /// Works for any year the rule describes, including southern
    /// hemisphere zones where DST spans the year boundary and
    /// negative-DST zones (Ireland).
    pub fn offset_at(&self, utc_secs: i64) -> (i32, bool) {
        if !self.has_dst() {
            return (self.std_offset_secs, false);
        }
        // Year of the instant in standard time, then check the
        // neighbouring years' transitions so a DST period that
        // started last year (southern hemisphere) is honoured.
        let approx_days = (utc_secs + self.std_offset_secs as i64).div_euclid(86_400);
        let (year, _, _) = civil_from_days(approx_days);
        let mut best: Option<(i64, bool, i32)> = None;
        for y in [year - 1, year, year + 1] {
            for t in self.transitions_for_year(y) {
                if t.0 <= utc_secs && best.is_none_or(|b| t.0 > b.0) {
                    best = Some(t);
                }
            }
        }
        match best {
            Some((_, is_dst, offset)) => (offset, is_dst),
            // Before every generated transition (only possible for
            // extreme negative years): standard time.
            None => (self.std_offset_secs, false),
        }
    }

    pub fn offset_secs_at(&self, utc_secs: i64) -> i64 {
        self.offset_at(utc_secs).0 as i64
    }
}

fn be_u32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

/// Bytes consumed by one TZif data block starting at `b[0]`
/// (44-byte header + transitions + types + abbreviations + leap
/// records + std/wall and UT/local indicators).
fn tzif_block_len(b: &[u8], wide: bool) -> Option<usize> {
    if b.get(..4)? != b"TZif" {
        return None;
    }
    let isutcnt = be_u32(b, 20)? as usize;
    let isstdcnt = be_u32(b, 24)? as usize;
    let leapcnt = be_u32(b, 28)? as usize;
    let timecnt = be_u32(b, 32)? as usize;
    let typecnt = be_u32(b, 36)? as usize;
    let charcnt = be_u32(b, 40)? as usize;
    let tsz = if wide { 8 } else { 4 };
    let total = 44usize
        .checked_add(timecnt.checked_mul(tsz)?)?
        .checked_add(timecnt)?
        .checked_add(typecnt.checked_mul(6)?)?
        .checked_add(charcnt)?
        .checked_add(leapcnt.checked_mul(tsz + 4)?)?
        .checked_add(isstdcnt)?
        .checked_add(isutcnt)?;
    (total <= b.len()).then_some(total)
}

/// Extract the POSIX TZ footer string from raw TZif bytes
/// (version 2+ files: `\n<TZ string>\n` after the 64-bit block).
/// `None` for v1 files, missing/empty footers, or malformed input.
pub fn extract_tzif_footer(bytes: &[u8]) -> Option<String> {
    let version = *bytes.get(4)?;
    if version < b'2' {
        return None;
    }
    let first = tzif_block_len(bytes, false)?;
    let second = tzif_block_len(bytes.get(first..)?, true)?;
    let rest = bytes.get(first + second..)?;
    // Footer is "\n" TZ "\n"; tolerate a missing trailing newline.
    let rest = rest.strip_prefix(b"\n")?;
    let end = rest.iter().position(|c| *c == b'\n').unwrap_or(rest.len());
    let footer = std::str::from_utf8(rest.get(..end)?).ok()?.trim();
    (!footer.is_empty()).then(|| footer.to_string())
}

/// Convenience: footer rule of a TZif file, parsed.
pub fn tzif_footer_rule(bytes: &[u8]) -> Option<PosixTz> {
    PosixTz::parse(&extract_tzif_footer(bytes)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utc(y: i64, mo: u32, d: u32, h: i64) -> i64 {
        days_from_civil(y, mo, d) * 86_400 + h * 3600
    }

    #[test]
    fn new_york_dst_beyond_2037() {
        let tz = PosixTz::parse("EST5EDT,M3.2.0,M11.1.0").unwrap();
        // 2040: DST starts Sun Mar 11 02:00 EST = 07:00Z,
        // ends Sun Nov 4 02:00 EDT = 06:00Z.
        assert_eq!(tz.offset_at(utc(2040, 1, 15, 12)), (-5 * 3600, false));
        assert_eq!(tz.offset_at(utc(2040, 7, 15, 12)), (-4 * 3600, true));
        assert_eq!(tz.offset_at(utc(2040, 3, 11, 6)), (-5 * 3600, false));
        assert_eq!(tz.offset_at(utc(2040, 3, 11, 7)), (-4 * 3600, true));
        assert_eq!(tz.offset_at(utc(2040, 11, 4, 5)), (-4 * 3600, true));
        assert_eq!(tz.offset_at(utc(2040, 11, 4, 6)), (-5 * 3600, false));
        // Still cycling in 2050 (start Mar 13, end Nov 6).
        assert_eq!(tz.offset_at(utc(2050, 3, 13, 6)).0, -5 * 3600);
        assert_eq!(tz.offset_at(utc(2050, 3, 13, 7)).0, -4 * 3600);
        assert_eq!(tz.offset_at(utc(2050, 11, 6, 6)).0, -5 * 3600);
        let tr = tz.transitions_for_year(2040);
        assert_eq!(tr.len(), 2);
        assert_eq!(tr[0], (utc(2040, 3, 11, 7), true, -4 * 3600));
        assert_eq!(tr[1], (utc(2040, 11, 4, 6), false, -5 * 3600));
    }

    #[test]
    fn berlin_last_sunday_and_utc_basis() {
        // Real footer uses /3 wall; EU rules are 01:00 UTC, which
        // some files spell with the u suffix — both must agree here
        // (03:00 CEST = 01:00Z, 02:00 CET = 01:00Z).
        let wall = PosixTz::parse("CET-1CEST,M3.5.0,M10.5.0/3").unwrap();
        let utc_basis = PosixTz::parse("CET-1CEST,M3.5.0/1u,M10.5.0/1u").unwrap();
        // 2040: last Sundays Mar 25 / Oct 28.
        for tz in [&wall, &utc_basis] {
            assert_eq!(tz.offset_at(utc(2040, 1, 15, 12)), (3600, false));
            assert_eq!(tz.offset_at(utc(2040, 7, 15, 12)), (2 * 3600, true));
            assert_eq!(tz.offset_at(utc(2040, 3, 25, 0)).0, 3600);
            assert_eq!(tz.offset_at(utc(2040, 3, 25, 1)).0, 2 * 3600);
            assert_eq!(tz.offset_at(utc(2040, 10, 28, 0)).0, 2 * 3600);
            assert_eq!(tz.offset_at(utc(2040, 10, 28, 1)).0, 3600);
        }
    }

    #[test]
    fn sydney_southern_hemisphere_spans_year_boundary() {
        let tz = PosixTz::parse("AEST-10AEDT,M10.1.0,M4.1.0/3").unwrap();
        // January is DST (started previous October).
        assert_eq!(tz.offset_at(utc(2041, 1, 15, 0)), (11 * 3600, true));
        assert_eq!(tz.offset_at(utc(2040, 7, 15, 0)), (10 * 3600, false));
        // 2040: DST ends Sun Apr 1 03:00 AEDT = Mar 31 16:00Z;
        // starts Sun Oct 7 02:00 AEST = Oct 6 16:00Z.
        assert_eq!(tz.offset_at(utc(2040, 3, 31, 15)).0, 11 * 3600);
        assert_eq!(tz.offset_at(utc(2040, 3, 31, 16)).0, 10 * 3600);
        assert_eq!(tz.offset_at(utc(2040, 10, 6, 15)).0, 10 * 3600);
        assert_eq!(tz.offset_at(utc(2040, 10, 6, 16)).0, 11 * 3600);
    }

    #[test]
    fn fractional_offsets_and_fixed_zones() {
        let ktm = PosixTz::parse("<+0545>-5:45").unwrap();
        assert_eq!(ktm.offset_at(utc(2040, 6, 1, 0)), (5 * 3600 + 2700, false));
        assert!(!ktm.has_dst());
        let jst = PosixTz::parse("JST-9").unwrap();
        assert_eq!(jst.offset_secs_at(utc(2050, 1, 1, 0)), 9 * 3600);
        // Lord Howe: 30-minute DST step.
        let lh = PosixTz::parse("<+1030>-10:30<+11>-11,M10.1.0,M4.1.0/1:30").unwrap();
        assert_eq!(lh.offset_at(utc(2040, 1, 15, 0)).0, 11 * 3600);
        assert_eq!(lh.offset_at(utc(2040, 7, 15, 0)).0, 10 * 3600 + 1800);
        // Chatham 45-minute offsets.
        let ch = PosixTz::parse("<+1245>-12:45<+1345>,M9.5.0/2:45,M4.1.0/3:45").unwrap();
        assert_eq!(ch.offset_at(utc(2040, 1, 15, 0)).0, 13 * 3600 + 2700);
        assert_eq!(ch.offset_at(utc(2040, 7, 15, 0)).0, 12 * 3600 + 2700);
    }

    #[test]
    fn julian_and_day_of_year_rules() {
        // J60 = Mar 1 always; day 59 (0-based) = Feb 29 in leap
        // years, Mar 1 otherwise. 2040 is a leap year.
        let j = PosixTz::parse("EST5EDT,J60,J300").unwrap();
        assert_eq!(j.offset_at(utc(2040, 2, 29, 12)).0, -5 * 3600);
        assert_eq!(j.offset_at(utc(2040, 3, 1, 12)).0, -4 * 3600);
        let n = PosixTz::parse("EST5EDT,59,299").unwrap();
        assert_eq!(n.offset_at(utc(2040, 2, 29, 12)).0, -4 * 3600);
        assert_eq!(n.offset_at(utc(2041, 2, 28, 12)).0, -5 * 3600);
        assert_eq!(n.offset_at(utc(2041, 3, 1, 12)).0, -4 * 3600);
    }

    #[test]
    fn negative_dst_ireland_and_time_suffixes() {
        // tzdata Europe/Dublin footer (older form): standard IST
        // (+1), "DST" GMT (0) in winter.
        let dub = PosixTz::parse("IST-1GMT0,M10.5.0,M3.5.0/1").unwrap();
        assert_eq!(dub.offset_at(utc(2040, 7, 15, 12)), (3600, false));
        assert_eq!(dub.offset_at(utc(2040, 1, 15, 12)), (0, true));
        // /24 and negative transition times shift the day.
        let late = PosixTz::parse("EST5EDT,M3.2.0/24,M11.1.0").unwrap();
        // Start Mar 11 24:00 EST = Mar 12 05:00Z in 2040.
        assert_eq!(late.offset_at(utc(2040, 3, 12, 4)).0, -5 * 3600);
        assert_eq!(late.offset_at(utc(2040, 3, 12, 5)).0, -4 * 3600);
        let early = PosixTz::parse("EST5EDT,M3.2.0/-2,M11.1.0").unwrap();
        assert_eq!(early.offset_at(utc(2040, 3, 11, 2)).0, -5 * 3600);
        assert_eq!(early.offset_at(utc(2040, 3, 11, 3)).0, -4 * 3600);
        // s suffix: expressed in standard time even for the end rule.
        let s = PosixTz::parse("EST5EDT,M3.2.0,M11.1.0/2s").unwrap();
        assert_eq!(s.offset_at(utc(2040, 11, 4, 6)).0, -4 * 3600);
        assert_eq!(s.offset_at(utc(2040, 11, 4, 7)).0, -5 * 3600);
    }

    #[test]
    fn parse_rejects_malformed() {
        for bad in [
            "",
            "EST",
            "ES5",
            "EST25",
            "EST5EDT,M13.2.0,M11.1.0",
            "EST5EDT,M3.6.0,M11.1.0",
            "EST5EDT,M3.2.7,M11.1.0",
            "EST5EDT,J0,J300",
            "EST5EDT,J366,J300",
            "EST5EDT,366,300",
            "EST5EDT,M3.2.0",
            "EST5EDT,M3.2.0,M11.1.0junk",
            "<>5",
            "EST5:99",
        ] {
            assert!(PosixTz::parse(bad).is_none(), "accepted {bad:?}");
        }
        // DST name with no rules: tzcode default Apr/Oct rules.
        let d = PosixTz::parse("EST5EDT").unwrap();
        assert_eq!(d.offset_at(utc(2040, 7, 1, 0)).0, -4 * 3600);
        assert_eq!(d.offset_at(utc(2040, 1, 1, 0)).0, -5 * 3600);
    }

    #[test]
    fn footer_extraction_from_system_tzdata() {
        // Real TZif files when tzdata is installed; skip otherwise.
        let Ok(bytes) = std::fs::read("/usr/share/zoneinfo/America/New_York") else {
            return;
        };
        let footer = extract_tzif_footer(&bytes).expect("NY footer");
        assert_eq!(footer, "EST5EDT,M3.2.0,M11.1.0");
        let rule = tzif_footer_rule(&bytes).unwrap();
        assert_eq!(rule.offset_at(utc(2040, 7, 15, 12)).0, -4 * 3600);
        if let Ok(berlin) = std::fs::read("/usr/share/zoneinfo/Europe/Berlin") {
            assert_eq!(
                extract_tzif_footer(&berlin).as_deref(),
                Some("CET-1CEST,M3.5.0,M10.5.0/3")
            );
        }
        // Truncated / v1 / garbage inputs yield None, never panic.
        assert!(extract_tzif_footer(&bytes[..20]).is_none());
        assert!(extract_tzif_footer(b"TZif\0garbage").is_none());
        assert!(extract_tzif_footer(&[]).is_none());
    }
}
