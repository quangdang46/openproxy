#![forbid(unsafe_code)]

// The real API above is `unsafe`-free at the library level. The
// code too, but the feature is transitional; `#![forbid(unsafe_code)]`
// is intentionally not asserted crate-wide.

use js_values::js::{as_number, is_undefined, number_to_string};
use serde_json::{Map, Value};

/// JS whitespace set for `String.prototype.trim` (UTF-16 code units;
/// every member is a BMP char, so `char` comparison is exact).
fn is_js_ws(c: char) -> bool {
    matches!(
        c,
        '\u{0009}'..='\u{000d}'
            | '\u{0020}'
            | '\u{00a0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200a}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202f}'
            | '\u{205f}'
            | '\u{3000}'
            | '\u{feff}'
    )
}

/// `String.prototype.trim` with the JS whitespace set.
fn js_trim(s: &str) -> &str {
    s.trim_matches(is_js_ws)
}

/// `v == null`-style nullish check: `null` or JS `undefined`
/// (`{"$undefined":true}`).
fn is_nullish(v: &Value) -> bool {
    v.is_null() || is_undefined(v)
}

/// JS `typeof` for the plain-JSON + `$num`/`$undefined` domain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Str,
    Num,
    Bool,
    Undef,
    Obj,
}

fn kind(v: &Value) -> Kind {
    if is_undefined(v) {
        return Kind::Undef;
    }
    match v {
        Value::String(_) => Kind::Str,
        Value::Number(_) => Kind::Num,
        Value::Bool(_) => Kind::Bool,
        Value::Null | Value::Array(_) => Kind::Obj,
        Value::Object(o) => {
            // `{"$num": "…"}` encodes a JS number (NaN/±Infinity/-0 or a
            // plain literal); a lone `$num` key with a decodable payload
            // is `typeof "number"`.
            if o.len() == 1 && o.contains_key("$num") && as_number(v).is_some() {
                Kind::Num
            } else {
                Kind::Obj
            }
        }
    }
}

/// `obj(v)`: `v && typeof v === "object" && !Array.isArray(v)`.
fn as_obj(v: &Value) -> Option<&Value> {
    (kind(v) == Kind::Obj && !v.is_null() && !matches!(v, Value::Array(_))).then_some(v)
}

/// `num(v)`: `typeof v === "number" && Number.isFinite(v)`.
fn as_finite_num(v: &Value) -> Option<f64> {
    if kind(v) != Kind::Num {
        return None;
    }
    as_number(v).filter(|n| n.is_finite())
}

/// `v?.[k]` / `v[k]` member read: only plain objects have the
/// properties we read (arrays/strings expose none of these keys; JS
/// `undefined`/`null` receivers yield `undefined`).
fn member_get<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    v.as_object()?.get(key)
}

/// `str(o, k)`: member string with non-empty JS-trim → trimmed string.
fn member_str(o: &Value, k: &str) -> Option<String> {
    let v = member_get(o, k)?;
    if kind(v) != Kind::Str {
        return None;
    }
    let s = v.as_str()?;
    let t = js_trim(s);
    (!t.is_empty()).then(|| t.to_string())
}

/// `String(v)` for the plain-JSON + marker domain (model_name
/// coercion): strings verbatim, numbers via V8-exact `Number#toString`,
/// booleans `"true"`/`"false"`, arrays join with `,` (nullish → `""`),
/// other objects `"[object Object]"`, `undefined` → `"undefined"`.
fn to_string_typed(v: &Value) -> String {
    match kind(v) {
        Kind::Str => v.as_str().unwrap_or_default().to_string(),
        Kind::Num => number_to_string(as_number(v).unwrap_or(f64::NAN)),
        Kind::Bool => v.as_bool().unwrap_or(false).to_string(),
        Kind::Undef => "undefined".to_string(),
        Kind::Obj => match v {
            Value::Null => "null".to_string(),
            Value::Array(items) => items
                .iter()
                .map(|x| {
                    if is_nullish(x) {
                        String::new()
                    } else {
                        to_string_typed(x)
                    }
                })
                .collect::<Vec<_>>()
                .join(","),
            _ => "[object Object]".to_string(),
        },
    }
}

/// The membership fields `parseMembership` extracts — each `Option`
/// maps to a conditionally-present key in the JS result object.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Membership {
    /// `hasTokenPlan` — present iff `has_token_plan` was a boolean.
    pub has_token_plan: Option<bool>,
    /// `opGroupId` — trimmed `op_group_id`.
    pub op_group_id: Option<String>,
    /// `tier` — trimmed `token_plan_tier`.
    pub tier: Option<String>,
    /// `expiresAt` — `token_plan_expires_at` when `> 0`.
    pub expires_at: Option<f64>,
    /// `balance` — `total_remaining_amount` or numeric/string
    /// `opcredit_balance`.
    pub balance: Option<String>,
}

impl Membership {
    /// The JS-shaped object: only `Some` fields, in the original's
    /// literal key order (`hasTokenPlan`, `opGroupId`, `tier`,
    /// `expiresAt`, `balance`).
    pub fn to_value(&self) -> Value {
        let mut o = Map::new();
        if let Some(h) = self.has_token_plan {
            o.insert("hasTokenPlan".into(), Value::Bool(h));
        }
        if let Some(g) = &self.op_group_id {
            o.insert("opGroupId".into(), Value::String(g.clone()));
        }
        if let Some(t) = &self.tier {
            o.insert("tier".into(), Value::String(t.clone()));
        }
        if let Some(n) = self.expires_at
            && let Some(num) = serde_json::Number::from_f64(n)
        {
            o.insert("expiresAt".into(), Value::Number(num));
        }
        if let Some(b) = &self.balance {
            o.insert("balance".into(), Value::String(b.clone()));
        }
        Value::Object(o)
    }
}

/// `parseMembership(e)` → [`Membership`].
///
/// Port of `parseMembership` (`open-sse/services/minimaxCodeUsage.js:99`):
/// reads `e[k] ?? e.data[k]` for each field — `op_group_id`,
/// `token_plan_tier` (trimmed non-empty strings), `has_token_plan`
/// (boolean only), `token_plan_expires_at` (finite number `> 0`), and
/// `balance` (`op_credit_summary.total_remaining_amount` else a
/// trimmed-string or finite-number `opcredit_balance`).
///
/// Infallible — the JS original always returns an object.
pub fn parse_membership(e: &Value) -> Membership {
    let d = member_get(e, "data").and_then(as_obj);
    // pick(k) = e?.[k] ?? d?.[k]  (?? falls through on null AND undefined)
    let pick = |k: &str| -> Option<&Value> {
        let ev = if is_nullish(e) {
            None
        } else {
            member_get(e, k)
        };
        match ev {
            Some(v) if !is_nullish(v) => Some(v),
            _ => d.and_then(|dv| member_get(dv, k)),
        }
    };
    // s(k): string with non-empty trim → trimmed string
    let s = |k: &str| -> Option<String> {
        let v = pick(k)?;
        if kind(v) != Kind::Str {
            return None;
        }
        let t = js_trim(v.as_str()?);
        (!t.is_empty()).then(|| t.to_string())
    };
    // has: typeof pick === "boolean" ? pick : undefined
    let has = pick("has_token_plan").and_then(|v| {
        if kind(v) == Kind::Bool {
            v.as_bool()
        } else {
            None
        }
    });
    let ends = pick("token_plan_expires_at").and_then(as_finite_num);
    // sum = obj(e?.op_credit_summary) ?? obj(d?.op_credit_summary)
    let sum = as_obj(member_get(e, "op_credit_summary").unwrap_or(&Value::Null)).or_else(|| {
        d.and_then(|dv| member_get(dv, "op_credit_summary"))
            .and_then(as_obj)
    });
    // bal = str(sum,"total_remaining_amount") ?? fallback(opcredit_balance)
    let bal: Option<String> = member_str(sum.unwrap_or(&Value::Null), "total_remaining_amount")
        .or_else(|| {
            let v = pick("opcredit_balance")?;
            match kind(v) {
                Kind::Str => {
                    let t = js_trim(v.as_str()?);
                    (!t.is_empty()).then(|| t.to_string())
                }
                Kind::Num => as_number(v).filter(|n| n.is_finite()).map(number_to_string),
                _ => None,
            }
        });

    Membership {
        has_token_plan: has,
        op_group_id: s("op_group_id"),
        tier: s("token_plan_tier"),
        expires_at: ends.filter(|n| *n > 0.0),
        balance: bal,
    }
}

/// One M Plan rate window — the JS row
/// `{name, used, total, remaining, remainingPercentage, resetAt}`.
#[derive(Debug, Clone, PartialEq)]
pub struct PlanWindow {
    /// Window label, e.g. `"7 days"`, `"301 minutes"`, `"Allowance"`,
    /// or `"<Model> · <label>"` for non-general models.
    pub name: String,
    /// `100 - remaining` (percent used).
    pub used: f64,
    /// Always `100` in the JS original.
    pub total: f64,
    /// Remaining percent, clamped to `[0, 100]` (or `0` for status 2).
    pub remaining: f64,
    /// Same value as `remaining` (the JS emits both keys).
    pub remaining_percentage: f64,
    /// ISO-8601 reset timestamp, or `None` for the JS `null`.
    pub reset_at: Option<String>,
}

impl PlanWindow {
    /// The JS-shaped window object (`resetAt: null` when absent).
    pub fn to_value(&self) -> Value {
        let num = |n: f64| {
            serde_json::Number::from_f64(n)
                .map(Value::Number)
                .unwrap_or(Value::Null)
        };
        serde_json::json!({
            "name": self.name,
            "used": num(self.used),
            "total": num(self.total),
            "remaining": num(self.remaining),
            "remainingPercentage": num(self.remaining_percentage),
            "resetAt": self.reset_at.clone().map(Value::String).unwrap_or(Value::Null),
        })
    }
}

/// Days-from-civil / civil-from-days (Howard Hinnant's algorithm) —
/// ported verbatim from the scaffold for `Date#toISOString` parity.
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

/// `new Date(ms).toISOString()` — ECMAScript `Date` range is
/// ±8.64e15 ms; outside → the JS `RangeError: Invalid time value`.
fn epoch_to_iso(ms: f64) -> Result<String, String> {
    if !ms.is_finite() || ms.abs() > 8_640_000_000_000_000.0 {
        return Err("Invalid time value".into());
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

/// `parsePlanWindows(body)` → the M Plan rate windows.
///
/// Port of `parsePlanWindows` (`.minimaxCodeUsage.orig.js`): throws
/// (as `Err`) the `base_resp.status_msg`/`"MiniMax said N"` message on
/// a non-zero `status_code`, `"no plan in the reply"` when neither
/// `base_resp` nor a `model_remains` array is present, and
/// `"Invalid time value"` when a reset timestamp leaves the ECMAScript
/// `Date` range. Per `model_remains` entry it emits up to two windows
/// (interval + weekly), skipping status-3 rows, the
/// both-statuses-3-and-zero-totals row, and windows whose status is 3
/// or whose remaining-percent is absent with status ≠ 2.
pub fn parse_plan_windows(body: &Value) -> Result<Vec<PlanWindow>, String> {
    let br = member_get(body, "base_resp").and_then(as_obj);
    if let Some(brv) = br
        && let Some(sc) = member_get(brv, "status_code")
        && kind(sc) == Kind::Num
        && let Some(n) = as_number(sc)
        && n != 0.0
    {
        let msg = member_str(brv, "status_msg")
            .unwrap_or_else(|| format!("MiniMax said {}", number_to_string(n)));
        return Err(msg);
    }
    let mr = member_get(body, "model_remains");
    let has_mr = matches!(mr, Some(Value::Array(_)));
    if br.is_none() && !has_mr {
        return Err("no plan in the reply".into());
    }
    // ms(n) = n < 1e12 ? n * 1000 : n  (epoch seconds → ms heuristic)
    let ms = |n: f64| -> f64 { if n < 1e12 { n * 1000.0 } else { n } };
    let items: &[Value] = match mr {
        Some(Value::Array(a)) => a,
        _ => &[],
    };
    let mut out = Vec::new();
    for k in items {
        // name = String(k?.model_name ?? "").trim()
        let name = {
            let mv = if is_nullish(k) {
                None
            } else {
                member_get(k, "model_name")
            };
            let raw = match mv {
                Some(v) if !is_nullish(v) => to_string_typed(v),
                _ => String::new(),
            };
            js_trim(&raw).to_string()
        };
        if name.is_empty() {
            continue;
        }
        let num_of = |key: &str| -> Option<f64> { member_get(k, key).and_then(as_finite_num) };
        let zero_of = |key: &str| -> bool { num_of(key) == Some(0.0) };
        // Skip rows where both windows are exhausted-and-zero.
        if num_of("current_interval_status") == Some(3.0)
            && num_of("current_weekly_status") == Some(3.0)
            && zero_of("current_interval_total_count")
            && zero_of("current_weekly_total_count")
        {
            continue;
        }
        let general = name.to_lowercase() == "general";
        let specs = [
            (
                num_of("current_interval_remaining_percent"),
                num_of("current_interval_status").unwrap_or(0.0),
                num_of("start_time").unwrap_or(0.0),
                num_of("end_time").unwrap_or(0.0),
                false,
            ),
            (
                num_of("current_weekly_remaining_percent"),
                num_of("current_weekly_status").unwrap_or(0.0),
                num_of("weekly_start_time").unwrap_or(0.0),
                num_of("weekly_end_time").unwrap_or(0.0),
                true,
            ),
        ];
        for (left_v, status, start, end, week) in specs {
            if status == 3.0 || (left_v.is_none() && status != 2.0) {
                continue;
            }
            // Math.max(0, Math.min(100, x.left)) — manual form keeps the
            // JS -0 → +0 normalization that f64::clamp would lose.
            #[allow(clippy::manual_clamp)]
            let left = if status == 2.0 {
                0.0
            } else {
                let l = left_v.unwrap_or(f64::NAN);
                l.clamp(0.0, 100.0)
            };
            let mut span = 0.0f64;
            if start > 0.0 && end > start {
                span = ms(end) - ms(start);
            } else if week {
                span = 7.0 * 86_400_000.0;
            }
            let label: String = if week {
                "7 days".to_string()
            } else if span > 86_400_000.0 && span % 86_400_000.0 == 0.0 {
                format!("{} days", number_to_string(span / 86_400_000.0))
            } else if span >= 3_600_000.0 && span % 3_600_000.0 == 0.0 {
                format!("{} hours", number_to_string(span / 3_600_000.0))
            } else if span > 0.0 {
                format!("{} minutes", number_to_string((span / 60_000.0).floor()))
            } else {
                "Allowance".to_string()
            };
            // windowName = general ? label : `${UpperFirst(name)} · ${label}`
            // — JS `name[0].toUpperCase()` on the first UTF-16 unit;
            // char-wise uppercase is equivalent for the reachable cases
            // (non-BMP first chars are surrogate pairs that uppercase to
            // themselves).
            let window_name = if general {
                label
            } else {
                let mut wn = String::new();
                let mut chars = name.chars();
                if let Some(first) = chars.next() {
                    wn.extend(first.to_uppercase());
                    wn.push_str(chars.as_str());
                }
                wn.push_str(" · ");
                wn.push_str(&label);
                wn
            };
            out.push(PlanWindow {
                name: window_name,
                used: 100.0 - left,
                total: 100.0,
                remaining: left,
                remaining_percentage: left,
                reset_at: if end > 0.0 {
                    Some(epoch_to_iso(ms(end))?)
                } else {
                    None
                },
            });
        }
    }
    Ok(out)
}

// ---- ported engine section ----

fn is_undef(v: &Value) -> bool {
    js_values::js::is_undefined(v)
}

fn marker<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    let o = v.as_object()?;
    (o.len() == 1).then(|| o.get(key)).flatten()
}

fn js_typeof(v: &Value) -> &'static str {
    match v {
        Value::Null => "object",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "object",
        Value::Object(_) => {
            if js_values::js::string_units(v).is_some() {
                "string"
            } else if js_values::js::as_number(v).is_some() {
                "number"
            } else if marker(v, "$bigint").is_some() {
                "bigint"
            } else if marker(v, "$undefined").is_some() {
                "undefined"
            } else {
                "object"
            }
        }
    }
}

fn member_get_value<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    if let Some(entries) = marker(v, "$utf16obj").and_then(|e| e.as_array()) {
        let ku: Vec<u16> = key.encode_utf16().collect();
        for pair in entries {
            if let Some(arr) = pair.as_array()
                && arr.len() == 2
                && let Some(u) = js_values::js::string_units(&arr[0])
                && u == ku
            {
                return Some(&arr[1]);
            }
        }
        return None;
    }
    v.as_object()?.get(key)
}

fn is_nullish_value(v: &Value) -> bool {
    v.is_null() || is_undef(v)
}

/// `obj(v)`: `v && typeof v === "object" && !Array.isArray(v)`.
fn as_obj_value(v: &Value) -> Option<&Value> {
    if js_typeof(v) == "object" && !v.is_null() && !matches!(v, Value::Array(_)) {
        Some(v)
    } else {
        None
    }
}

fn is_js_ws_value(u: u16) -> bool {
    matches!(u,
        0x0009..=0x000D | 0x0020 | 0x00A0 | 0x1680 | 0x2000..=0x200A
        | 0x2028 | 0x2029 | 0x202F | 0x205F | 0x3000 | 0xFEFF)
}

fn units_trim(units: &[u16]) -> &[u16] {
    let mut a = 0;
    let mut b = units.len();
    while a < b && is_js_ws_value(units[a]) {
        a += 1;
    }
    while b > a && is_js_ws_value(units[b - 1]) {
        b -= 1;
    }
    &units[a..b]
}

fn units_to_string(units: &[u16]) -> String {
    String::from_utf16_lossy(units)
}

/// `str(o, k)`: member string with non-empty trim → trimmed string.
fn member_str_value(o: &Value, k: &str) -> Option<String> {
    let v = member_get_value(o, k)?;
    if js_typeof(v) != "string" {
        return None;
    }
    let u = js_values::js::string_units(v).unwrap_or_default();
    let t = units_trim(&u);
    if t.is_empty() {
        None
    } else {
        Some(units_to_string(t))
    }
}

/// JS `String(v)` ToString → UTF-16 units (compact; objects → "[object
/// Object]" or array join; Buffer → UTF-8; Uint8Array → byte join).
fn to_string_units(v: &Value) -> Vec<u16> {
    match js_typeof(v) {
        "string" => js_values::js::string_units(v).unwrap_or_default(),
        "number" => js_values::js::as_number(v)
            .map(|n| js_values::js::number_to_string(n).encode_utf16().collect())
            .unwrap_or_default(),
        "boolean" => (if matches!(v, Value::Bool(true)) {
            "true"
        } else {
            "false"
        })
        .encode_utf16()
        .collect(),
        "undefined" => "undefined".encode_utf16().collect(),
        "bigint" => marker(v, "$bigint")
            .and_then(|b| b.as_str())
            .unwrap_or_default()
            .encode_utf16()
            .collect(),
        "object" => {
            if v.is_null() {
                return "null".encode_utf16().collect();
            }
            if marker(v, "$buffer").is_some() {
                let data: Vec<u8> = marker(v, "$buffer")
                    .and_then(|m| m.as_array())
                    .map(|a| {
                        a.iter()
                            .map(|x| {
                                let n = js_to_number_lossy(x);
                                if n.is_finite() {
                                    n.trunc().rem_euclid(256.0) as u8
                                } else {
                                    0
                                }
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                return String::from_utf8_lossy(&data).encode_utf16().collect();
            }
            if marker(v, "$bytes").is_some() {
                let data = marker(v, "$bytes")
                    .and_then(|m| m.as_array())
                    .map(|a| {
                        a.iter()
                            .map(|x| {
                                let n = js_to_number_lossy(x);
                                (if n.is_finite() {
                                    n.trunc().rem_euclid(256.0) as i64
                                } else {
                                    0
                                })
                                .to_string()
                            })
                            .collect::<Vec<_>>()
                            .join(",")
                    })
                    .unwrap_or_default();
                return data.encode_utf16().collect();
            }
            if let Value::Array(items) = v {
                let mut out = Vec::new();
                for (i, x) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(b',' as u16);
                    }
                    if !is_nullish_value(x) {
                        out.extend(to_string_units(x));
                    }
                }
                return out;
            }
            "[object Object]".encode_utf16().collect()
        }
        _ => Vec::new(),
    }
}

fn js_to_number_lossy(v: &Value) -> f64 {
    match js_typeof(v) {
        "number" => js_values::js::as_number(v).unwrap_or(f64::NAN),
        "boolean" => {
            if matches!(v, Value::Bool(true)) {
                1.0
            } else {
                0.0
            }
        }
        "string" => {
            let u = js_values::js::string_units(v).unwrap_or_default();
            let t = units_trim(&u);
            let s = units_to_string(t);
            if s.is_empty() {
                0.0
            } else {
                s.parse::<f64>().unwrap_or(f64::NAN)
            }
        }
        "object" if v.is_null() => 0.0,
        "undefined" => f64::NAN,
        _ => f64::NAN,
    }
}

fn epoch_to_iso_value(ms: f64) -> Result<String, String> {
    if !ms.is_finite() || ms.abs() > 8_640_000_000_000_000.0 {
        return Err("RangeError: Invalid time value".into());
    }
    let ms_i = ms.trunc() as i64;
    let days = ms_i.div_euclid(86_400_000);
    let rem = ms_i.rem_euclid(86_400_000);
    let (y, m, d) = civil_from_days_value(days);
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

fn civil_from_days_value(z: i64) -> (i64, u32, u32) {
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

/// `parseMembership(e)`.
pub fn parse_membership_value(e: &Value) -> Result<Value, String> {
    let d = as_obj_value(member_get_safe(e, "data"));
    // pick(k) = e?.[k] ?? d?.[k]
    let pick = |k: &str| -> Option<&Value> {
        let ev = member_get_safe(e, k);
        if !is_nullish_value(ev) {
            Some(ev)
        } else {
            d.and_then(|dv| member_get_value(dv, k))
        }
    };
    // s(k): string with non-empty trim → trimmed string
    let s = |k: &str| -> Option<String> {
        let v = pick(k)?;
        if js_typeof(v) != "string" {
            return None;
        }
        let u = js_values::js::string_units(v).unwrap_or_default();
        let t = units_trim(&u);
        if t.is_empty() {
            None
        } else {
            Some(units_to_string(t))
        }
    };
    // has: typeof pick === "boolean" ? pick : undefined
    let has_v = pick("has_token_plan");
    let has: Option<bool> = has_v.and_then(|v| v.as_bool());
    let ends = pick("token_plan_expires_at").and_then(as_finite_num);
    // sum = obj(e?.op_credit_summary) ?? obj(d?.op_credit_summary)
    let sum = as_obj_value(member_get_safe(e, "op_credit_summary")).or_else(|| {
        d.and_then(|dv| member_get_value(dv, "op_credit_summary"))
            .and_then(as_obj)
    });
    // bal = str(sum,"total_remaining_amount") ?? fallback(opcredit_balance)
    let bal: Option<String> = member_str_opt(sum, "total_remaining_amount").or_else(|| {
        let v = pick("opcredit_balance")?;
        match js_typeof(v) {
            "string" => {
                let u = js_values::js::string_units(v).unwrap_or_default();
                let t = units_trim(&u);
                if t.is_empty() {
                    None
                } else {
                    Some(units_to_string(t))
                }
            }
            "number" => js_values::js::as_number(v)
                .filter(|n| n.is_finite())
                .map(js_values::js::number_to_string),
            _ => None,
        }
    });

    let mut o = Map::new();
    if let Some(h) = has {
        o.insert("hasTokenPlan".into(), Value::Bool(h));
    }
    if let Some(g) = s("op_group_id") {
        o.insert("opGroupId".into(), Value::String(g));
    }
    if let Some(t) = s("token_plan_tier") {
        o.insert("tier".into(), Value::String(t));
    }
    if let Some(n) = ends
        && n > 0.0
    {
        o.insert("expiresAt".into(), js_values::js::number(n));
    }
    if let Some(b) = bal {
        o.insert("balance".into(), Value::String(b));
    }
    Ok(Value::Object(o))
}

/// `e?.key` — optional-chain member (nullish e → undefined).
fn member_get_safe<'a>(v: &'a Value, key: &str) -> &'a Value {
    if is_nullish_value(v) {
        return &Value::Null; // placeholder replaced below
    }
    member_get_value(v, key).unwrap_or(&Value::Null)
}

fn member_str_opt(o: Option<&Value>, k: &str) -> Option<String> {
    member_str_value(o?, k)
}

/// `parsePlanWindows(body)`.
pub fn parse_plan_windows_value(body: &Value) -> Result<Value, String> {
    let br = as_obj_value(member_get_safe(body, "base_resp"));
    if let Some(brv) = br
        && let Some(sc) = member_get_value(brv, "status_code")
        && js_typeof(sc) == "number"
        && let Some(n) = js_values::js::as_number(sc)
        && n != 0.0
    {
        let msg = member_str_value(brv, "status_msg")
            .unwrap_or_else(|| format!("MiniMax said {}", js_values::js::number_to_string(n)));
        return Err(msg);
    }
    let mr = member_get_safe(body, "model_remains");
    let has_mr = matches!(mr, Value::Array(_));
    if br.is_none() && !has_mr {
        return Err("no plan in the reply".into());
    }
    let ms = |n: f64| -> f64 { if n < 1e12 { n * 1000.0 } else { n } };
    let items: &[Value] = if let Value::Array(a) = mr { a } else { &[] };
    let mut out = Vec::new();
    for k in items {
        // name = String(k?.model_name ?? "").trim()
        let name_units = {
            let mv = if is_nullish_value(k) {
                None
            } else {
                member_get_value(k, "model_name")
            };
            let raw = match mv {
                Some(v) if !is_nullish_value(v) => to_string_units(v),
                _ => "".encode_utf16().collect::<Vec<u16>>(),
            };
            units_trim(&raw).to_vec()
        };
        if name_units.is_empty() {
            continue;
        }
        // skip when both statuses are 3 and both totals are 0
        let num_of =
            |key: &str| -> Option<f64> { member_get_value(k, key).and_then(as_finite_num) };
        let zero_of = |key: &str| -> bool { num_of(key) == Some(0.0) };
        if num_of("current_interval_status") == Some(3.0)
            && num_of("current_weekly_status") == Some(3.0)
            && zero_of("current_interval_total_count")
            && zero_of("current_weekly_total_count")
        {
            continue;
        }
        let general = String::from_utf16_lossy(&name_units).to_lowercase() == "general";
        let mk = |left_k: &str, status_k: &str, start_k: &str, end_k: &str, week: bool| {
            (
                num_of(left_k),
                num_of(status_k).unwrap_or(0.0),
                num_of(start_k).unwrap_or(0.0),
                num_of(end_k).unwrap_or(0.0),
                week,
            )
        };
        for (left_v, status, start, end, week) in [
            mk(
                "current_interval_remaining_percent",
                "current_interval_status",
                "start_time",
                "end_time",
                false,
            ),
            mk(
                "current_weekly_remaining_percent",
                "current_weekly_status",
                "weekly_start_time",
                "weekly_end_time",
                true,
            ),
        ] {
            if status == 3.0 || (left_v.is_none() && status != 2.0) {
                continue;
            }
            let left = if status == 2.0 {
                0.0
            } else {
                // Math.max(0, Math.min(100, x.left)) — manual form keeps the
                // JS -0 → +0 normalization that f64::clamp would lose.
                #[allow(clippy::manual_clamp)]
                let l = left_v.unwrap_or(f64::NAN);
                l.clamp(0.0, 100.0)
            };
            let mut span = 0.0f64;
            if start > 0.0 && end > start {
                span = ms(end) - ms(start);
            } else if week {
                span = 7.0 * 86_400_000.0;
            }
            let label: Vec<u16> = if week {
                "7 days".encode_utf16().collect()
            } else if span > 86_400_000.0 && span % 86_400_000.0 == 0.0 {
                format!(
                    "{} days",
                    js_values::js::number_to_string(span / 86_400_000.0)
                )
                .encode_utf16()
                .collect()
            } else if span >= 3_600_000.0 && span % 3_600_000.0 == 0.0 {
                format!(
                    "{} hours",
                    js_values::js::number_to_string(span / 3_600_000.0)
                )
                .encode_utf16()
                .collect()
            } else if span > 0.0 {
                format!(
                    "{} minutes",
                    js_values::js::number_to_string((span / 60_000.0).floor())
                )
                .encode_utf16()
                .collect()
            } else {
                "Allowance".encode_utf16().collect()
            };
            // windowName = general ? label : `${name[0].toUpperCase()+name.slice(1)} · ${label}`
            let window_name: Vec<u16> = if general {
                label
            } else {
                let mut wn = Vec::new();
                // name[0].toUpperCase() — single UTF-16 unit
                if let Some(&first) = name_units.first() {
                    if !(0xD800..=0xDFFF).contains(&first) {
                        let ch = char::from_u32(first as u32).unwrap_or('\u{FFFD}');
                        wn.extend(ch.to_uppercase().collect::<String>().encode_utf16());
                    } else {
                        wn.push(first);
                    }
                }
                wn.extend_from_slice(&name_units[1.min(name_units.len())..]);
                wn.extend(" · ".encode_utf16());
                wn.extend(label);
                wn
            };
            let mut row = Map::new();
            row.insert("name".into(), js_values::js::utf16_string(&window_name));
            row.insert("used".into(), js_values::js::number(100.0 - left));
            row.insert("total".into(), js_values::js::number(100.0));
            row.insert("remaining".into(), js_values::js::number(left));
            row.insert("remainingPercentage".into(), js_values::js::number(left));
            row.insert(
                "resetAt".into(),
                if end > 0.0 {
                    Value::String(epoch_to_iso_value(ms(end))?)
                } else {
                    Value::Null
                },
            );
            out.push(Value::Object(row));
        }
    }
    Ok(Value::Array(out))
}
