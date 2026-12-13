//! JS number/date parsing shared by credential/token refresh (V8 subset).

/// JS `ToNumber(string)`: whole trimmed string must be a valid literal.
pub(crate) fn js_str_to_number(s: &str) -> f64 {
    const JS_WS: &[u16] = &[
        0x20, 0x09, 0x0a, 0x0d, 0x0b, 0x0c, 0xa0, 0x1680, 0x2000, 0x2001, 0x2002, 0x2003, 0x2004,
        0x2005, 0x2006, 0x2007, 0x2008, 0x2009, 0x200a, 0x2028, 0x2029, 0x202f, 0x205f, 0x3000,
        0xfeff,
    ];
    let units: Vec<u16> = s.encode_utf16().collect();
    let is_ws = |u: u16| JS_WS.contains(&u);
    let start = units.iter().position(|u| !is_ws(*u)).unwrap_or(units.len());
    let end = units
        .iter()
        .rposition(|u| !is_ws(*u))
        .map(|i| i + 1)
        .unwrap_or(start);
    let t = String::from_utf16_lossy(&units[start..end.max(start)]);
    if t.is_empty() {
        return 0.0;
    }
    // recorded-literal: JS ToNumber accepts the caller-spelled literals
    // "Infinity"/"+Infinity"/"-Infinity"; they are input vocabulary, not output.
    if t == "Infinity" || t == "+Infinity" {
        return f64::INFINITY;
    }
    // recorded-literal: see above — "-Infinity" is a ToNumber input spelling.
    if t == "-Infinity" {
        return f64::NEG_INFINITY;
    }
    for (prefix, radix) in [
        ("0x", 16),
        ("0X", 16),
        ("0b", 2),
        ("0B", 2),
        ("0o", 8),
        ("0O", 8),
    ] {
        if let Some(h) = t.strip_prefix(prefix) {
            if !h.is_empty() && h.chars().all(|c| c.is_digit(radix)) {
                return u128::from_str_radix(h, radix)
                    .map(|n| n as f64)
                    .unwrap_or(f64::NAN);
            }
            return f64::NAN;
        }
    }
    if is_js_decimal_literal(&t) {
        t.parse::<f64>().unwrap_or(f64::NAN)
    } else {
        f64::NAN
    }
}

pub(crate) fn is_js_decimal_literal(s: &str) -> bool {
    let b = s.as_bytes();
    let mut i = 0;
    if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
        i += 1;
    }
    let mut digits = false;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
        digits = true;
    }
    if i < b.len() && b[i] == b'.' {
        i += 1;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
            digits = true;
        }
    }
    if !digits {
        return false;
    }
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        i += 1;
        if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
            i += 1;
        }
        let start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == start {
            return false;
        }
    }
    i == b.len()
}

// ---- date parsing ----
// ---- Date -----------------------------------------------------------------------

const MAX_TIME_MS: f64 = 8.64e15;
/// `Date` time clip: NaN/±Infinity/out-of-range → NaN, else truncate toward 0.
pub(crate) fn time_clip(ms: f64) -> f64 {
    if !ms.is_finite() || ms.abs() > MAX_TIME_MS {
        return f64::NAN;
    }
    let t = ms.trunc();
    if t == 0.0 { 0.0 } else { t }
}

/// `new Date().toISOString()` / `date.toISOString()` for an epoch-ms value.
pub(crate) fn epoch_to_iso(ms: f64) -> Result<String, String> {
    if !ms.is_finite() || ms.abs() > MAX_TIME_MS {
        return Err("RangeError: Invalid time value".into());
    }
    let ms_i = ms.trunc() as i64;
    let days = ms_i.div_euclid(86_400_000);
    let rem = ms_i.rem_euclid(86_400_000);
    let (y, m, d) = civil_from_days(days);
    let hh = rem / 3_600_000;
    let mm = rem % 3_600_000 / 60_000;
    let ss = rem % 60_000 / 1_000;
    let fff = rem % 1_000;
    let ystr = if (0..=9999).contains(&y) {
        format!("{y:04}")
    } else if y < 0 {
        format!("-{:06}", -y)
    } else {
        format!("+{y:06}")
    };
    Ok(format!(
        "{ystr}-{m:02}-{d:02}T{hh:02}:{mm:02}:{ss:02}.{fff:03}Z"
    ))
}

/// Howard Hinnant's civil-from-days.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// V8 `Date.parse` ISO-8601 subset → epoch ms (NaN when unparseable).
/// Accepts: `YYYY`, `YYYY-MM`, `YYYY-MM-DD`, expanded `±YYYYYY` years,
/// `[Tt ]HH:MM[:SS[.frac]]`, zone `Z|z|±HH:MM|±HHMM`; date-only → UTC,
/// offset-less date-time → host-local, day overflow allowed (Feb 30 → Mar 1).
pub(crate) fn js_date_parse_str(s: &str) -> f64 {
    let u: Vec<u16> = s.encode_utf16().collect();
    js_date_parse_units(&u)
}

pub(crate) fn js_date_parse_units(units: &[u16]) -> f64 {
    // Work on ASCII; any non-ASCII → NaN (all accepted forms are ASCII).
    if units.iter().any(|u| *u > 0x7F) {
        return f64::NAN;
    }
    let s = String::from_utf16_lossy(units);
    let s = s.trim_matches(|c: char| {
        matches!(
            c,
            '\u{0009}'..='\u{000d}' | ' ' | '\u{00a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}'
                | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}'
        )
    });
    if s.is_empty() {
        return f64::NAN;
    }
    let r = js_date_parse_iso(s);
    if r.is_nan() {
        js_date_parse_legacy(s)
    } else {
        r
    }
}

/// V8 ISO-8601 subset (strict forms only; legacy fallback lives separately).
fn js_date_parse_iso(s: &str) -> f64 {
    let b = s.as_bytes();
    let n = b.len();
    let mut i = 0usize;

    // Year: 4 digits, or sign + 6 digits.
    let year: i64;
    if i < n && (b[i] == b'+' || b[i] == b'-') {
        if i + 7 > n {
            return f64::NAN;
        }
        let sign = if b[i] == b'-' { -1i64 } else { 1i64 };
        let mut y = 0i64;
        for j in 1..7 {
            if !b[i + j].is_ascii_digit() {
                return f64::NAN;
            }
            y = y * 10 + (b[i + j] - b'0') as i64;
        }
        year = sign * y;
        i += 7;
    } else {
        if i + 4 > n {
            return f64::NAN;
        }
        let mut y = 0i64;
        for j in 0..4 {
            if !b[i + j].is_ascii_digit() {
                return f64::NAN;
            }
            y = y * 10 + (b[i + j] - b'0') as i64;
        }
        year = y;
        i += 4;
    }

    let mut month: i64 = 1;
    let mut day: i64 = 1;

    // Optional -MM and -DD.
    if i < n && b[i] == b'-' {
        if i + 3 > n || !b[i + 1].is_ascii_digit() || !b[i + 2].is_ascii_digit() {
            return f64::NAN;
        }
        month = (b[i + 1] - b'0') as i64 * 10 + (b[i + 2] - b'0') as i64;
        i += 3;
        if !(1..=12).contains(&month) {
            return f64::NAN;
        }
        if i < n && b[i] == b'-' {
            if i + 3 > n || !b[i + 1].is_ascii_digit() || !b[i + 2].is_ascii_digit() {
                return f64::NAN;
            }
            day = (b[i + 1] - b'0') as i64 * 10 + (b[i + 2] - b'0') as i64;
            i += 3;
            if !(1..=31).contains(&day) {
                return f64::NAN;
            }
        }
    }

    // Optional time part: [Tt ]HH:MM[:SS[.frac]] — hour alone invalid.
    let mut hour = 0i64;
    let mut minute = 0i64;
    let mut second = 0i64;
    let mut frac_ms = 0.0f64;
    let mut has_time = false;
    let mut zone_min: Option<i64> = None; // None → date-only UTC or local
    let mut local_time = false;

    if i < n && (b[i] == b'T' || b[i] == b't' || b[i] == b' ') {
        i += 1;
        has_time = true;
        local_time = true;
        // HH:MM required.
        if i + 5 > n
            || !b[i].is_ascii_digit()
            || !b[i + 1].is_ascii_digit()
            || b[i + 2] != b':'
            || !b[i + 3].is_ascii_digit()
            || !b[i + 4].is_ascii_digit()
        {
            return f64::NAN;
        }
        hour = (b[i] - b'0') as i64 * 10 + (b[i + 1] - b'0') as i64;
        minute = (b[i + 3] - b'0') as i64 * 10 + (b[i + 4] - b'0') as i64;
        i += 5;
        if hour > 24 || minute > 59 {
            return f64::NAN;
        }
        if i < n && b[i] == b':' {
            i += 1;
            if i + 2 > n || !b[i].is_ascii_digit() || !b[i + 1].is_ascii_digit() {
                return f64::NAN;
            }
            second = (b[i] - b'0') as i64 * 10 + (b[i + 1] - b'0') as i64;
            i += 2;
            if second > 59 {
                return f64::NAN;
            }
            if i < n && b[i] == b'.' {
                i += 1;
                let start = i;
                while i < n && b[i].is_ascii_digit() {
                    i += 1;
                }
                if i == start {
                    return f64::NAN;
                }
                let digits = i - start;
                let frac_str: String = s[start..i].chars().collect();
                let frac = frac_str.parse::<f64>().unwrap_or(0.0);
                frac_ms = (frac / 10f64.powi(digits as i32) * 1000.0).trunc();
            }
        }
        if hour == 24 && (minute != 0 || second != 0 || frac_ms != 0.0) {
            return f64::NAN;
        }
        // Zone.
        if i < n {
            match b[i] {
                b'Z' | b'z' => {
                    i += 1;
                    zone_min = Some(0);
                    local_time = false;
                }
                b'+' | b'-' => {
                    let sign = if b[i] == b'-' { -1i64 } else { 1i64 };
                    i += 1;
                    // ±HH then mandatory :MM or MM.
                    if i + 2 > n || !b[i].is_ascii_digit() || !b[i + 1].is_ascii_digit() {
                        return f64::NAN;
                    }
                    let zh = (b[i] - b'0') as i64 * 10 + (b[i + 1] - b'0') as i64;
                    i += 2;
                    let zm;
                    if i < n && b[i] == b':' {
                        i += 1;
                        if i + 2 > n || !b[i].is_ascii_digit() || !b[i + 1].is_ascii_digit() {
                            return f64::NAN;
                        }
                        zm = (b[i] - b'0') as i64 * 10 + (b[i + 1] - b'0') as i64;
                        i += 2;
                    } else if i + 2 <= n && b[i].is_ascii_digit() && b[i + 1].is_ascii_digit() {
                        zm = (b[i] - b'0') as i64 * 10 + (b[i + 1] - b'0') as i64;
                        i += 2;
                    } else {
                        return f64::NAN;
                    }
                    if zh > 23 || zm > 59 {
                        return f64::NAN;
                    }
                    zone_min = Some(sign * (zh * 60 + zm));
                    local_time = false;
                }
                _ => return f64::NAN,
            }
        }
    }

    if i != n {
        return f64::NAN;
    }

    // "YYYY" alone → Jan 1 UTC (V8). "YYYY-MM" → day 1 UTC.
    let days = days_from_civil(year, month, day);
    let mut secs = days * 86_400 + hour * 3600 + minute * 60 + second;
    if let Some(zm) = zone_min {
        secs -= zm * 60;
    } else if has_time && local_time {
        // Local time → UTC: iterate offset once (DST edge approximation).
        let t0 = secs as f64 * 1000.0;
        let off1 = local_offset_seconds(t0);
        let t1 = t0 - off1 as f64 * 1000.0;
        let off2 = local_offset_seconds(t1);
        secs -= off2 as i64;
    }
    let ms = secs as f64 * 1000.0 + frac_ms;
    time_clip(ms)
}

/// UTC offset in seconds for the host TZ at `utc_ms` (two-pass handled by caller).
fn local_offset_seconds(utc_ms: f64) -> i32 {
    let Some(dt) = chrono::DateTime::from_timestamp_millis(utc_ms.trunc() as i64) else {
        return 0;
    };
    dt.with_timezone(&chrono::Local).offset().local_minus_utc()
}

// ---- V8 legacy Date.parse fallback ----------------------------------------------
//
// Covers the probed V8 grammar: optional leading junk/weekday words, month-name
// dates in any order, US-style numeric dates (month-first unless the first
// number exceeds 31), flexible separators (space , . - / and none), optional
// HH:MM[:SS[.frac]] with space-separated AM/PM, and zone words
// (UTC/GMT/Z + US abbreviations). Missing year defaults to 2001; a 1-2 digit
// year uses the ≤49→2000s / ≥50→1900s pivot. Everything is host-local unless a
// zone is given. Also covered (Node/V8-probed 2026-12-12, TZ=UTC and
// TZ=America/New_York): lone numbers (0→2000, 1-12→month of 2001,
// 13-31→NaN, 32-99→pivot year, ≥100→literal year, >6 digits→NaN),
// two-number M/D (2001) and Y/M, space-separated numeric triples,
// `GMT±HH[:MM]`/`UTC±H` and post-time numeric `±HHMM`/`±HH:MM` zones,
// trailing parenthetical comments (ignored, as V8 does), and a
// trailing time component >59 being dropped to 0 (`10:60`→10:00).
// Residual: V8's legacy grammar is implementation-defined (ECMA-262
// only mandates the ISO form) and unbounded — e.g. junk-word skipping
// beyond leading words, ordinal suffixes (NaN in V8), and zone
// abbreviations outside the US set above (IST/CET/JST → NaN in V8,
// matched here) may still diverge on unprobed spellings; every
// probed form is pinned by tests in the auth copy.

const MONTH_NAMES: [&str; 12] = [
    "january",
    "february",
    "march",
    "april",
    "may",
    "june",
    "july",
    "august",
    "september",
    "october",
    "november",
    "december",
];

/// alpha word → month index (1-12) when it is a ≥3-letter prefix of the full
/// month name (case-insensitive; "sept" works via the september prefix).
fn month_from_word(w: &str) -> Option<i64> {
    let lw = w.to_ascii_lowercase();
    if lw.len() < 3 {
        return None;
    }
    MONTH_NAMES
        .iter()
        .position(|m| m.starts_with(&lw))
        .map(|i| i as i64 + 1)
}

/// Zone word → offset minutes east of UTC.
fn zone_offset_minutes(w: &str) -> Option<i64> {
    Some(match w.to_ascii_lowercase().as_str() {
        "utc" | "gmt" | "z" | "ut" => 0,
        "est" => -300,
        "edt" => -240,
        "cst" => -360,
        "cdt" => -300,
        "mst" => -420,
        "mdt" => -360,
        "pst" => -480,
        "pdt" => -420,
        _ => return None,
    })
}

struct Lp<'a> {
    b: &'a [u8],
    i: usize,
}

impl<'a> Lp<'a> {
    fn skip_seps(&mut self) {
        // Field separators: whitespace, comma, dot, dash, slash.
        while self.i < self.b.len()
            && matches!(
                self.b[self.i],
                b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c | b',' | b'.' | b'-' | b'/'
            )
        {
            self.i += 1;
        }
    }
    fn skip_ws(&mut self) {
        while self.i < self.b.len() && self.b[self.i].is_ascii_whitespace() {
            self.i += 1;
        }
    }
    /// 1+ ASCII digits → value (saturating at i64::MAX for absurd lengths).
    fn uint(&mut self) -> Option<(i64, usize)> {
        let s = self.i;
        let mut v: i64 = 0;
        while self.i < self.b.len() && self.b[self.i].is_ascii_digit() {
            v = v
                .saturating_mul(10)
                .saturating_add((self.b[self.i] - b'0') as i64);
            self.i += 1;
        }
        if self.i == s {
            None
        } else {
            Some((v, self.i - s))
        }
    }
    fn word_str(&self, s: usize, len: usize) -> String {
        String::from_utf8_lossy(&self.b[s..s + len]).into_owned()
    }
}

/// 2-digit-or-fewer year pivot: ≤49 → 2000s, ≥50 → 1900s; ≥3 digits literal.
fn legacy_year(v: i64, digits: usize) -> i64 {
    if digits <= 2 {
        if v <= 49 { v + 2000 } else { v + 1900 }
    } else {
        v
    }
}

/// Parse `HH:MM[:SS[.frac]]` + optional space-separated AM/PM. Returns
/// (hour, minute, second, frac_ms).
fn legacy_time(p: &mut Lp) -> Option<(i64, i64, i64, f64)> {
    let save = p.i;
    let (h, hd) = p.uint()?;
    if hd > 2 || p.i >= p.b.len() || p.b[p.i] != b':' {
        p.i = save;
        return None;
    }
    p.i += 1;
    let (m_raw, md) = p.uint()?;
    if md != 2 {
        p.i = save;
        return None;
    }
    // V8 drops a trailing overflowing component to 0 (`10:60` → 10:00,
    // `10:00:60` → 10:00:00) but rejects overflow mid-time (`10:60:30`,
    // `10:00:60.5` → NaN) — probed against Node.
    let m = if m_raw > 59 {
        if p.i < p.b.len() && p.b[p.i] == b':' {
            p.i = save;
            return None;
        }
        0
    } else {
        m_raw
    };
    let mut sec = 0i64;
    let mut frac = 0.0f64;
    if p.i < p.b.len() && p.b[p.i] == b':' {
        p.i += 1;
        let (s2, sd) = p.uint()?;
        if sd != 2 {
            p.i = save;
            return None;
        }
        if s2 > 59 {
            if p.i < p.b.len() && p.b[p.i] == b'.' {
                p.i = save;
                return None;
            }
            sec = 0;
        } else {
            sec = s2;
        }
        if p.i < p.b.len() && p.b[p.i] == b'.' {
            p.i += 1;
            let fs = p.i;
            let mut val = 0.0f64;
            let mut digits = 0usize;
            while p.i < p.b.len() && p.b[p.i].is_ascii_digit() {
                if digits < 18 {
                    val = val * 10.0 + (p.b[p.i] - b'0') as f64;
                }
                digits += 1;
                p.i += 1;
            }
            if digits == 0 {
                p.i = save;
                return None;
            }
            frac = (val / 10f64.powi(digits.min(18) as i32) * 1000.0).trunc();
            let _ = fs;
        }
    }
    // AM/PM requires preceding whitespace.
    let mut ampm: Option<bool> = None; // true = PM
    let mut j = p.i;
    if j < p.b.len() && p.b[j].is_ascii_whitespace() {
        while j < p.b.len() && p.b[j].is_ascii_whitespace() {
            j += 1;
        }
        let ws = j;
        while j < p.b.len() && p.b[j].is_ascii_alphabetic() {
            j += 1;
        }
        if j > ws {
            let w = String::from_utf8_lossy(&p.b[ws..j]).to_ascii_lowercase();
            ampm = match w.as_str() {
                "am" | "a.m." => Some(false),
                "pm" | "p.m." => Some(true),
                _ => None,
            };
            // "a.m." contains dots — alpha_word scan stops at '.', so also try
            // the dotted form by re-scanning generously below.
            if ampm.is_none() {
                // Try consuming [ap].m. style: rewind and match manually.
                j = ws;
                let mut k = j;
                while k < p.b.len() && (p.b[k].is_ascii_alphabetic() || p.b[k] == b'.') {
                    k += 1;
                }
                let w2 = String::from_utf8_lossy(&p.b[ws..k]).to_ascii_lowercase();
                ampm = match w2.as_str() {
                    "am" | "a.m." => Some(false),
                    "pm" | "p.m." => Some(true),
                    _ => None,
                };
                j = k;
            }
            if ampm.is_some() {
                p.i = j;
            }
        }
    }
    let (mut hour, minute, second) = (h, m, sec);
    match ampm {
        Some(is_pm) => {
            if !(0..=12).contains(&hour) {
                p.i = save;
                return None;
            }
            hour = hour % 12 + if is_pm { 12 } else { 0 };
        }
        None => {
            if hour > 24 || (hour == 24 && (minute != 0 || second != 0 || frac != 0.0)) {
                p.i = save;
                return None;
            }
        }
    }
    Some((hour, minute, second, frac))
}

/// Signed zone offset at the cursor: `±H`, `±HH`, `±HHMM` or `±HH:MM`
/// (minutes >59 drop to 0, as V8 does for `+2360`). `None` (cursor
/// restored) when no digits follow the sign.
fn legacy_zone_offset(p: &mut Lp) -> Option<i64> {
    let save = p.i;
    let sign: i64 = match p.b.get(p.i) {
        Some(b'+') => 1,
        Some(b'-') => -1,
        _ => return None,
    };
    p.i += 1;
    let Some((hh, hd)) = p.uint() else {
        p.i = save;
        return None;
    };
    if hd > 2 {
        // `+0530` glued form: 3-4 digits split HHMM.
        if hd > 4 {
            p.i = save;
            return None;
        }
        let mm = hh % 100;
        let hh = hh / 100;
        return Some(sign * (hh * 60 + if mm > 59 { 0 } else { mm }));
    }
    let mut mm = 0i64;
    if p.i < p.b.len() && p.b[p.i] == b':' {
        p.i += 1;
        match p.uint() {
            Some((m, 2)) => mm = if m > 59 { 0 } else { m },
            _ => {
                p.i = save;
                return None;
            }
        }
    } else if hd == 2 {
        // Glued minutes only when exactly two more digits and then a
        // non-digit (`+0530`); `+05` alone is whole hours.
        let save_m = p.i;
        if let Some((m, 2)) = p.uint() {
            if p.i >= p.b.len() || !p.b[p.i].is_ascii_digit() {
                mm = if m > 59 { 0 } else { m };
            } else {
                p.i = save_m;
            }
        } else {
            p.i = save_m;
        }
    }
    Some(sign * (hh * 60 + mm))
}

/// Full legacy parse → epoch ms (NaN when it doesn't match).
fn js_date_parse_legacy(s: &str) -> f64 {
    let b = s.as_bytes();
    let mut p = Lp { b, i: 0 };

    // Skip leading words that aren't month names (weekday names, junk like
    // "XYZ" — V8 tolerates them) plus separators.
    loop {
        let save = p.i;
        if let Some((ws, wl)) = {
            let mut q = p.i;
            if q < b.len() && b[q].is_ascii_alphabetic() {
                while q < b.len() && b[q].is_ascii_alphabetic() {
                    q += 1;
                }
                Some((p.i, q - p.i))
            } else {
                None
            }
        } {
            let _ = wl;
            let word = p.word_str(ws, wl);
            if month_from_word(&word).is_some() {
                break; // date starts here — don't consume
            }
            p.i = ws + wl;
            p.skip_seps();
            if p.i == save {
                break;
            }
            continue;
        }
        p.i = save;
        break;
    }
    p.skip_ws();

    let mut year: i64 = 2001; // V8 default when the year is omitted
    let mut month: i64 = 0;
    let mut day: i64 = 1;
    let mut have_date = false;

    // Peek: alpha month word or digits?
    let save0 = p.i;
    if let Some((ws, wl)) = {
        if p.i < b.len() && b[p.i].is_ascii_alphabetic() {
            let mut q = p.i;
            while q < b.len() && b[q].is_ascii_alphabetic() {
                q += 1;
            }
            Some((p.i, q - p.i))
        } else {
            None
        }
    } {
        let word = p.word_str(ws, wl);
        if let Some(m) = month_from_word(&word) {
            month = m;
            p.i = ws + wl;
            p.skip_seps();
            have_date = true;
            // Numbers after the month: 1 → day(≤31, year=2001) or year(>31, day=1);
            // 2 → day + year.
            if let Some((a, ad)) = p.uint() {
                p.skip_seps();
                if a > 31 {
                    year = legacy_year(a, ad);
                    day = 1;
                } else {
                    day = a;
                    // Optional second number = year (a ':' after the digits
                    // means it was a time like "3:04", not a year).
                    p.skip_seps();
                    let save_n = p.i;
                    if p.i < b.len()
                        && b[p.i].is_ascii_digit()
                        && let Some((y, yd)) = p.uint()
                    {
                        if p.i < b.len() && b[p.i] == b':' {
                            p.i = save_n;
                        } else {
                            year = legacy_year(y, yd);
                        }
                    }
                }
            } else {
                // "Jan" alone → NaN (no date fields).
                return f64::NAN;
            }
        }
    }
    if !have_date {
        p.i = save0;
        // Numeric or day-first/year-first forms.
        if let Some((n1, d1)) = p.uint() {
            p.skip_seps();
            // Month-name after the number → day-first (≤31) or year-first (>31).
            if p.i < b.len() && b[p.i].is_ascii_alphabetic() {
                let mut q = p.i;
                while q < b.len() && b[q].is_ascii_alphabetic() {
                    q += 1;
                }
                let word = p.word_str(p.i, q - p.i);
                if let Some(m) = month_from_word(&word) {
                    month = m;
                    p.i = q;
                    p.skip_seps();
                    have_date = true;
                    if n1 > 31 {
                        // Year-first: Y Mon D
                        year = legacy_year(n1, d1);
                        if let Some((dv, dd)) = p.uint() {
                            day = dv;
                            let _ = dd;
                        } else {
                            return f64::NAN;
                        }
                    } else {
                        // Day-first: D Mon Y(optional → 2001)
                        day = n1;
                        let save_y = p.i;
                        if p.i < b.len()
                            && b[p.i].is_ascii_digit()
                            && let Some((y, yd)) = p.uint()
                        {
                            if p.i < b.len() && b[p.i] == b':' {
                                p.i = save_y;
                            } else {
                                year = legacy_year(y, yd);
                            }
                        }
                    }
                }
            }
            if !have_date {
                // Pure numeric date: 1-3 numbers separated by `/`, `.`, `-`
                // or whitespace. 3: first >31 → Y/M/D, else M/D/Y. 2: first
                // >31 (or 0) → Y/M (day 1), 1-12 → M/D of 2001. 1: lone
                // number — 0 → 2000, 1-12 → that month of 2001, 13-31 → NaN,
                // 32-99 → pivot year, ≥100 → literal year (>6 digits → NaN).
                // All probed against Node/V8 (see header comment). A
                // following `HH:MM` is left for the time parser.
                p.i = save0;
                let mut nums: Vec<(i64, usize)> = vec![];
                for k in 0..3 {
                    if k > 0 {
                        let save_k = p.i;
                        if p.i < b.len() && matches!(b[p.i], b'/' | b'.' | b'-') {
                            p.i += 1;
                        } else {
                            p.skip_ws();
                            if p.i == save_k {
                                break;
                            }
                        }
                        p.skip_ws();
                        // `2024 10:00`: the next number starts a time, not
                        // another date field.
                        let save_n = p.i;
                        match p.uint() {
                            Some(t) => {
                                if p.i < b.len() && b[p.i] == b':' {
                                    p.i = save_k;
                                    break;
                                }
                                nums.push(t);
                            }
                            None => {
                                p.i = save_k;
                                break;
                            }
                        }
                        let _ = save_n;
                    } else {
                        match p.uint() {
                            Some(t) => nums.push(t),
                            None => break,
                        }
                    }
                }
                match nums.len() {
                    1 => {
                        let (v, digits) = nums[0];
                        if digits > 6 || (13..=31).contains(&v) {
                            return f64::NAN;
                        }
                        if v == 0 {
                            year = 2000;
                            month = 1;
                        } else if v <= 12 {
                            month = v;
                            year = 2001;
                        } else {
                            year = legacy_year(v, digits);
                            month = 1;
                        }
                        day = 1;
                        have_date = true;
                    }
                    2 => {
                        let (a, ad) = nums[0];
                        let (b2, _bd) = nums[1];
                        if a > 31 || a == 0 {
                            // Y/M — `2024/01`, `32/1` → 2032, `0/1` → 2000.
                            year = if a == 0 { 2000 } else { legacy_year(a, ad) };
                            month = b2;
                            day = 1;
                        } else if (1..=12).contains(&a) {
                            // M/D of 2001 — `1/2`, `2/30` → Mar 2 (overflow
                            // normalizes; day >31 is NaN in V8).
                            if !(1..=31).contains(&b2) {
                                return f64::NAN;
                            }
                            month = a;
                            day = b2;
                            year = 2001;
                        } else {
                            return f64::NAN;
                        }
                        have_date = true;
                    }
                    3 => {
                        have_date = true;
                        let y_m_d = nums[0].0 > 31;
                        let (yy, mm, dd) = if y_m_d {
                            (nums[0], nums[1], nums[2])
                        } else {
                            (nums[2], nums[0], nums[1])
                        };
                        year = legacy_year(yy.0, yy.1);
                        month = mm.0;
                        day = dd.0;
                    }
                    _ => return f64::NAN,
                }
            }
        }
    }
    if !have_date || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return f64::NAN;
    }

    // Optional time.
    let mut have_time = false;
    let mut hour = 0i64;
    let mut minute = 0i64;
    let mut second = 0i64;
    let mut frac = 0.0f64;
    {
        let save_t = p.i;
        p.skip_ws();
        if p.i < b.len() && b[p.i].is_ascii_digit() {
            if let Some((h, mi, s, f)) = legacy_time(&mut p) {
                have_time = true;
                hour = h;
                minute = mi;
                second = s;
                frac = f;
            } else {
                p.i = save_t;
            }
        } else {
            p.i = save_t;
        }
    }

    // Optional zone: a zone word (`PST`, `GMT`, optionally `GMT±HH[:MM]` /
    // `UTC±H`), a post-time numeric offset (`+0530`, `+05:30`, `+05` —
    // RFC 2822 form; without a time V8 rejects it), and/or a trailing
    // parenthetical comment, which V8 ignores (`(UTC)`, `(EST)`, any text).
    let mut zone_min: Option<i64> = None;
    p.skip_ws();
    if p.i < b.len() && b[p.i].is_ascii_alphabetic() {
        let mut q = p.i;
        while q < b.len() && b[q].is_ascii_alphabetic() {
            q += 1;
        }
        let word = p.word_str(p.i, q - p.i);
        if let Some(z) = zone_offset_minutes(&word) {
            zone_min = Some(z);
            p.i = q;
            // `GMT+05:30` / `UTC-5`: signed offset glued to GMT/UTC/UT.
            if z == 0
                && p.i < b.len()
                && matches!(b[p.i], b'+' | b'-')
                && let Some(off) = legacy_zone_offset(&mut p)
            {
                zone_min = Some(off);
            }
        }
    } else if have_time
        && p.i < b.len()
        && matches!(b[p.i], b'+' | b'-')
        && let Some(off) = legacy_zone_offset(&mut p)
    {
        zone_min = Some(off);
    }
    p.skip_ws();
    // Trailing parenthetical comment: ignored by V8.
    if p.i < b.len()
        && b[p.i] == b'('
        && let Some(close) = b[p.i..].iter().position(|&c| c == b')')
    {
        p.i += close + 1;
        p.skip_ws();
    }
    // A parenthetical may also precede the zone word (`(UTC) GMT`).
    if zone_min.is_none() && p.i < b.len() && b[p.i].is_ascii_alphabetic() {
        let mut q = p.i;
        while q < b.len() && b[q].is_ascii_alphabetic() {
            q += 1;
        }
        let word = p.word_str(p.i, q - p.i);
        if let Some(z) = zone_offset_minutes(&word) {
            zone_min = Some(z);
            p.i = q;
            p.skip_ws();
        }
    }
    if p.i != b.len() {
        return f64::NAN;
    }

    let days = days_from_civil(year, month, day);
    let mut secs = days * 86_400 + hour * 3600 + minute * 60 + second;
    if let Some(zm) = zone_min {
        secs -= zm * 60;
    } else {
        // Legacy dates are host-local wall time (even date-only).
        let t0 = secs as f64 * 1000.0;
        let off1 = local_offset_seconds(t0);
        let t1 = t0 - off1 as f64 * 1000.0;
        let off2 = local_offset_seconds(t1);
        secs -= off2 as i64;
    }
    time_clip(secs as f64 * 1000.0 + frac)
}

/// Wall-clock epoch ms (JS `Date.now()`), for credential-refresh defaults.
pub(crate) fn now_ms_pub() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64() * 1000.0)
        .floor()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn js_str_to_number_empty_is_zero() {
        assert_eq!(js_str_to_number(""), 0.0);
        assert_eq!(js_str_to_number("  \t\n"), 0.0);
    }

    #[test]
    fn js_str_to_number_radix_literals() {
        assert_eq!(js_str_to_number("0x1F"), 31.0);
        assert_eq!(js_str_to_number("0b101"), 5.0);
        assert_eq!(js_str_to_number("0o17"), 15.0);
    }

    #[test]
    fn js_str_to_number_decimal_and_exponent() {
        assert_eq!(js_str_to_number("1e3"), 1000.0);
        assert_eq!(js_str_to_number("  42  "), 42.0);
        assert_eq!(js_str_to_number("-1.5"), -1.5);
    }

    #[test]
    fn js_str_to_number_infinity_spellings() {
        assert_eq!(js_str_to_number("Infinity"), f64::INFINITY);
        assert_eq!(js_str_to_number("+Infinity"), f64::INFINITY);
        assert_eq!(js_str_to_number("-Infinity"), f64::NEG_INFINITY);
    }

    #[test]
    fn js_str_to_number_garbage_is_nan() {
        assert!(js_str_to_number("12abc").is_nan());
        assert!(js_str_to_number("0x").is_nan());
        assert!(js_str_to_number("abc").is_nan());
    }

    #[test]
    fn time_clip_non_finite_is_nan() {
        assert!(time_clip(f64::NAN).is_nan());
        assert!(time_clip(f64::INFINITY).is_nan());
        assert!(time_clip(f64::NEG_INFINITY).is_nan());
    }

    #[test]
    fn time_clip_range_and_truncation() {
        assert!(time_clip(8.64e15 + 1.0).is_nan());
        assert_eq!(time_clip(8.64e15), 8.64e15);
        assert_eq!(time_clip(123.9), 123.0);
        assert_eq!(time_clip(-123.9), -123.0);
    }

    #[test]
    fn time_clip_negative_zero_loses_sign() {
        let t = time_clip(-0.0);
        assert_eq!(t, 0.0);
        assert!(!t.is_sign_negative());
    }

    #[test]
    fn epoch_to_iso_epoch_is_iso_epoch() {
        assert_eq!(epoch_to_iso(0.0).unwrap(), "1970-01-01T00:00:00.000Z");
    }

    #[test]
    fn epoch_to_iso_overflow_is_range_error() {
        assert_eq!(
            epoch_to_iso(8.64e15 + 1.0),
            Err("RangeError: Invalid time value".to_string())
        );
        assert_eq!(
            epoch_to_iso(f64::NAN),
            Err("RangeError: Invalid time value".to_string())
        );
    }

    #[test]
    fn js_date_parse_date_only_is_utc_midnight() {
        // JS golden: Date.parse("2024-01-15") === 1705276800000 (UTC).
        assert_eq!(js_date_parse_str("2024-01-15"), 1_705_276_800_000.0);
        // Year-only → Jan 1 UTC; day overflow rolls into March (V8).
        assert_eq!(js_date_parse_str("2024"), 1_704_067_200_000.0);
        assert_eq!(js_date_parse_str("2024-02-30"), 1_709_251_200_000.0);
    }

    #[test]
    fn js_date_parse_legacy_probed_forms() {
        // Golden values probed against Node/V8 (TZ=America/New_York; the
        // GMT/offset suffixes pin these to UTC regardless of host TZ).
        // Lone numbers: 0→2000, 32-99→pivot year, ≥100→literal year.
        assert_eq!(js_date_parse_str("0 GMT"), 946_684_800_000.0);
        assert_eq!(js_date_parse_str("n-32 GMT"), 1_956_528_000_000.0);
        assert_eq!(js_date_parse_str("123 GMT"), -58_285_699_200_000.0);
        assert!(js_date_parse_str("13 GMT").is_nan());
        assert!(js_date_parse_str("key_name-13").is_nan());
        assert!(js_date_parse_str("1234567 GMT").is_nan());
        // Two-number M/D (2001) and Y/M; space-separated triples.
        assert_eq!(js_date_parse_str("1/2 GMT"), 978_393_600_000.0);
        assert_eq!(js_date_parse_str("2024/01 GMT"), 1_704_067_200_000.0);
        assert_eq!(js_date_parse_str("32/1 GMT"), 1_956_528_000_000.0);
        assert!(js_date_parse_str("1/32 GMT").is_nan());
        assert_eq!(js_date_parse_str("2024 01 15 GMT"), 1_705_276_800_000.0);
        assert_eq!(js_date_parse_str("01 15 2024 GMT"), 1_705_276_800_000.0);
        // Trailing time component >59 drops to 0; mid-time overflow NaN.
        assert_eq!(
            js_date_parse_str("Jan 15 2024 10:60 GMT"),
            1_705_312_800_000.0
        );
        assert_eq!(
            js_date_parse_str("Jan 15 2024 10:00:60 GMT"),
            1_705_312_800_000.0
        );
        assert!(js_date_parse_str("Jan 15 2024 10:60:30 GMT").is_nan());
        // Numeric/RFC-2822 zone, glued GMT offset, parenthetical comment.
        assert_eq!(
            js_date_parse_str("15 Jan 2024 10:00 +0530"),
            1_705_293_000_000.0
        );
        assert!(js_date_parse_str("15 Jan 2024 +0530").is_nan());
        assert_eq!(
            js_date_parse_str("Jan 15 2024 GMT+05:30"),
            1_705_257_000_000.0
        );
        assert_eq!(
            js_date_parse_str(
                "Mon Jan 15 2024 10:00:00 GMT+0000 \
                               (Coordinated Universal Time)"
            ),
            1_705_312_800_000.0
        );
        assert_eq!(
            js_date_parse_str("Jan 15 2024 (UTC) GMT"),
            1_705_276_800_000.0
        );
        // Zone abbreviations outside the US set are NaN in V8 too.
        assert!(js_date_parse_str("Jan 15 2024 IST").is_nan());
        assert!(js_date_parse_str("Jan 15 2024 XYZ").is_nan());
    }

    #[test]
    fn js_date_parse_garbage_is_nan() {
        assert!(js_date_parse_str("not a date").is_nan());
        assert!(js_date_parse_str("").is_nan());
    }
}
