//! The Rust port of `src/cli/utils/` (package `9router`, CJS).
//!
//! Ported: `comboModelId`, `showBox`, `showMenu`, `showTable`, `showStatus`,
//! `showHeader`, `truncate`, `maskKey`, `formatDate`, `formatNumber`,
//! `formatBytes`, `getRelativeTime`, `getPidFilePath`, plus the std IO
//! helpers (clipboard, stdin prompts/menus, pid-file/process/port polling).
//! `getEndpoint`/`getAvailableModelsGrouped`/`selectModelFromList` still
//! need the JS api client (HTTP); use their pure shaping cores instead.
//!
//! Caveats:
//! - JS `Date` local-time getters are reproduced as UTC: the recorder pins
//!   `TZ=UTC`, and the port has no tz database. Date strings without an
//!   explicit zone that JS parses as *local* time are treated as UTC — correct
//!   under `record`/`diff`/`gate`, divergent on non-UTC hosts if ever enabled.
//! - `path.join` is reproduced with POSIX semantics (`/`); on Windows the JS
//!   original would emit `\`.

#![forbid(unsafe_code)]

use serde_json::Value;

// ---------- JS value helpers ----------

fn undef() -> Value {
    js_values::js::undefined()
}

fn is_undef(v: &Value) -> bool {
    js_values::js::is_undefined(v)
}

fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        _ => {
            if is_undef(v) {
                false
            } else if let Some(n) = js_values::js::as_number(v) {
                n != 0.0 && !n.is_nan()
            } else {
                true
            }
        }
    }
}

/// JS `ToString` for the values these helpers see (`String(x)`, template
/// literals, `String(cell || "")`).
fn js_to_string(v: &Value) -> String {
    if is_undef(v) {
        return "undefined".to_string();
    }
    match v {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => js_values::js::number_to_string(n.as_f64().unwrap_or(f64::NAN)),
        Value::String(s) => s.clone(),
        Value::Array(a) => a
            .iter()
            .map(|x| {
                if is_undef(x) || matches!(x, Value::Null) {
                    String::new()
                } else {
                    js_to_string(x)
                }
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => {
            if let Some(n) = js_values::js::as_number(v) {
                return js_values::js::number_to_string(n);
            }
            if let Some(units) = js_values::js::string_units(v) {
                return String::from_utf16_lossy(&units);
            }
            "[object Object]".to_string()
        }
    }
}

/// The JS string a `serde_json::Value` carries, when it is one (`String`,
/// `$utf16` marker). `None` for non-strings — `path.join` throws there.
fn js_string_arg(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Object(_) => js_values::js::string_units(v).map(|u| String::from_utf16_lossy(&u)),
        _ => None,
    }
}

// ---------- UTF-16 string ops (JS `.length`, `substring`, `padEnd`) ----------

/// JS `String.prototype.substring(start, end)` on UTF-16 units: arguments are
/// `ToIntegerOrInfinity`'d (NaN → 0, trunc toward zero), negatives clamp to 0,
/// swapped when start > end, clamped to length.
fn js_substring(units: &[u16], start: f64, end: f64) -> String {
    let len = units.len() as f64;
    let to_int = |x: f64| -> f64 { if x.is_nan() { 0.0 } else { x.trunc() } };
    let mut a = to_int(start).clamp(0.0, len);
    let mut b = to_int(end).clamp(0.0, len);
    if a > b {
        std::mem::swap(&mut a, &mut b);
    }
    String::from_utf16_lossy(js_values::utf16::slice_units(units, a as usize, b as usize))
}

/// JS `String.prototype.padEnd(targetLength)`: pads with U+0020 to the given
/// UTF-16 length; `targetLength` is `ToLength`'d (trunc, clamp ≥ 0).
fn js_pad_end(s: &str, target: f64) -> String {
    let len = js_values::utf16::units(s).len() as f64;
    let want = if target.is_nan() || target <= 0.0 {
        0.0
    } else {
        target.trunc()
    };
    let pad = (want - len).max(0.0) as usize;
    if pad == 0 {
        return s.to_string();
    }
    format!("{}{}", s, " ".repeat(pad))
}

/// JS `String.prototype.repeat(count)`: count is `ToIntegerOrInfinity` (NaN → +0,
/// so `repeat(NaN)` is `""`); negative or non-finite throws
/// `RangeError: Invalid count value`; V8 also throws
/// `RangeError: Invalid string length` past its max string length — approximated
/// by a 1 GiB cap (inputs that large cannot be produced by these callers anyway).
fn js_repeat(unit: &str, count: f64) -> Result<String, String> {
    if count.is_nan() {
        // ToIntegerOrInfinity(NaN) → +0.
        return Ok(String::new());
    }
    if count < 0.0 || count.is_infinite() {
        return Err(format!(
            "RangeError: Invalid count value: {}",
            js_values::js::number_to_string(count)
        ));
    }
    let n = count.trunc() as u64;
    if n > 0x3FFF_FFFF {
        // Past V8's max string length the error changes (see fn doc).
        return Err("RangeError: Invalid string length".to_string());
    }
    let mut out = String::with_capacity(unit.len() * n as usize);
    for _ in 0..n {
        out.push_str(unit);
    }
    Ok(out)
}

// ---------- ANSI / box constants (display.js:5-22) ----------

const C_RESET: &str = "\x1b[0m";
const C_SUCCESS: &str = "\x1b[32m";
const C_ERROR: &str = "\x1b[31m";
const C_WARNING: &str = "\x1b[33m";
const C_INFO: &str = "\x1b[36m";
const C_DIM: &str = "\x1b[2m";
const C_BOLD: &str = "\x1b[1m";
const C_BRIGHT: &str = "\x1b[1m";
const C_CYAN: &str = "\x1b[36m";

fn color_for(t: &str) -> &'static str {
    match t {
        "success" => C_SUCCESS,
        "error" => C_ERROR,
        "warning" => C_WARNING,
        "info" => C_INFO,
        "dim" => C_DIM,
        "bold" | "bright" => C_BOLD,
        "cyan" => C_CYAN,
        _ => C_INFO, // `COLORS[type] || COLORS.info` — unknown falls back to info.
    }
}

fn utf16_len(s: &str) -> usize {
    js_values::utf16::units(s).len()
}

fn console_line(stdout: &mut String, s: &str) {
    stdout.push_str(s);
    stdout.push('\n');
}

// ---------- ports ----------

/// Port of `copyToClipboard` (`src/cli/utils/clipboard.js:8`): shells out to
/// `pbcopy`/`clip`, or `xclip -selection clipboard` then `xsel --clipboard
/// --input`. The original never throws — purely returns whether copy worked,
/// so every failure maps to `Ok(false)` and success to `Ok(true)`.
pub fn copy_to_clipboard(text: String) -> Result<bool, String> {
    use std::io::Write as _;
    use std::process::{Command, Stdio};

    fn run(cmd: &mut Command, text: &str) -> bool {
        let spawned = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        let mut child = match spawned {
            Ok(c) => c,
            Err(_) => return false,
        };
        if let Some(mut stdin) = child.stdin.take()
            && stdin.write_all(text.as_bytes()).is_err()
        {
            let _ = child.wait();
            return false;
        }
        match child.wait() {
            Ok(status) => status.success(),
            Err(_) => false,
        }
    }

    #[cfg(target_os = "macos")]
    let ok = run(&mut Command::new("pbcopy"), &text);
    #[cfg(target_os = "windows")]
    let ok = run(&mut Command::new("clip"), &text);
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let ok = run(
        Command::new("xclip").args(["-selection", "clipboard"]),
        &text,
    ) || run(Command::new("xsel").args(["--clipboard", "--input"]), &text);
    Ok(ok)
}

/// Port of `comboModelId` (`src/cli/utils/comboModelId.js:1`).
pub fn combo_model_id_value(model: serde_json::Value) -> Result<serde_json::Value, String> {
    // `typeof model === "string"` → return it.
    if let Value::String(s) = &model {
        return Ok(Value::String(s.clone()));
    }
    // `model?.fullModel` — string and truthy (non-empty).
    if let Some(v) = model.as_object().and_then(|m| m.get("fullModel"))
        && let Value::String(s) = v
        && !s.is_empty()
    {
        return Ok(Value::String(s.clone()));
    }
    // `typeof model?.provider === "string" && typeof model?.model === "string"`.
    if let Some(obj) = model.as_object() {
        let p = obj.get("provider");
        let m = obj.get("model");
        if let (Some(Value::String(ps)), Some(Value::String(ms))) = (p, m) {
            return Ok(Value::String(format!("{ps}/{ms}")));
        }
    }
    Ok(Value::Null)
}

/// Port of `showBox` (`src/cli/utils/display.js:32`).
pub fn show_box_port(
    title: String,
    content: String,
    width: Option<f64>,
    stdout: &mut String,
) -> Result<(), String> {
    // `width = 60` default.
    let width = width.unwrap_or(60.0);
    let inner_width = width - 4.0;
    let lines: Vec<&str> = content.split('\n').collect();

    // Top border: "┌" + "─"*2 + " title " + "─"*max(0, innerWidth - title.length - 3) + "┐"
    let title_len = utf16_len(&title) as f64;
    let fill = (inner_width - title_len - 3.0).max(0.0);
    let top = format!(
        "┌{} {} {}{}",
        js_repeat("─", 2.0)?,
        title,
        js_repeat("─", fill)?,
        "┐"
    );
    console_line(stdout, &top);

    // `line.padEnd(innerWidth)` — UTF-16 length.
    for line in lines {
        let padded = js_pad_end(line, inner_width);
        console_line(stdout, &format!("│ {} │", padded));
    }

    // "└" + "─"*(innerWidth+2) + "┘" — negative count throws RangeError in JS.
    let bottom = format!("└{}┘", js_repeat("─", inner_width + 2.0)?);
    console_line(stdout, &bottom);
    Ok(())
}

/// Port of `showMenu` (`src/cli/utils/display.js:64`).
pub fn show_menu_port(
    title: String,
    items: Vec<String>,
    footer: Option<String>,
    stdout: &mut String,
) -> Result<(), String> {
    console_line(stdout, &format!("\n{C_BOLD}{title}{C_RESET}"));
    console_line(
        stdout,
        &format!(
            "{}{}{}",
            C_DIM,
            js_repeat("─", utf16_len(&title) as f64)?,
            C_RESET
        ),
    );
    for (i, item) in items.iter().enumerate() {
        console_line(stdout, &format!("  {C_INFO}{}.{C_RESET} {}", i + 1, item));
    }
    // `if (footer)` — empty string is falsy.
    if let Some(f) = &footer
        && !f.is_empty()
    {
        console_line(stdout, &format!("\n{C_DIM}{f}{C_RESET}"));
    }
    console_line(stdout, "");
    Ok(())
}

/// JS `rows.length` for the `!headers.length || !rows.length` guard: arrays and
/// strings have a magic length, objects read the `length` property, `null` /
/// `undefined` throw a TypeError, and other primitives yield `undefined`
/// (falsy → early return).
fn js_length_prop(v: &Value) -> Result<Option<Value>, String> {
    if is_undef(v) {
        return Err(
            "TypeError: Cannot read properties of undefined (reading 'length')".to_string(),
        );
    }
    match v {
        Value::Null => {
            Err("TypeError: Cannot read properties of null (reading 'length')".to_string())
        }
        Value::Array(a) => Ok(Some(Value::from(a.len()))),
        Value::String(s) => Ok(Some(Value::from(utf16_len(s)))),
        Value::Object(o) => Ok(o.get("length").cloned()),
        _ => Ok(None),
    }
}

/// JS `row[i]`: strings index UTF-16 code units (plain or `$utf16` marker),
/// arrays index, objects read the decimal key, primitives give `undefined`;
/// `null`/`undefined` throw `TypeError: Cannot read properties of …`.
fn js_index(row: &Value, i: usize) -> Result<Option<Value>, String> {
    if is_undef(row) {
        return Err(format!(
            "TypeError: Cannot read properties of undefined (reading '{i}')"
        ));
    }
    if let Some(units) = js_values::js::string_units(row) {
        return Ok(units.get(i).map(|&u| js_values::js::utf16_string(&[u])));
    }
    match row {
        Value::Null => Err(format!(
            "TypeError: Cannot read properties of null (reading '{i}')"
        )),
        Value::Array(a) => Ok(a.get(i).cloned()),
        Value::Object(o) => Ok(o.get(&i.to_string()).cloned()),
        _ => Ok(None),
    }
}

/// `String(x || "")` — falsy → `""`, truthy → JS `ToString`.
fn cell_text(v: Option<Value>) -> String {
    match v {
        Some(x) if js_truthy(&x) => js_to_string(&x),
        _ => String::new(),
    }
}

/// Port of `showTable` (`src/cli/utils/display.js:83`). `rows` stays a `Value`
/// because JS reads `rows.length` and calls `rows.map`/`rows.forEach` — non-array
/// values either early-return (falsy `length`) or throw TypeErrors.
pub fn show_table_port(
    headers: Vec<String>,
    rows: Value,
    stdout: &mut String,
) -> Result<serde_json::Value, String> {
    // `if (!headers.length || !rows.length) return;` — headers is always an
    // array here; `rows.length` follows JS property semantics.
    if headers.is_empty() {
        return Ok(undef());
    }
    let rows_len = js_length_prop(&rows)?;
    match rows_len {
        Some(l) if js_truthy(&l) => {}
        _ => return Ok(undef()),
    }
    // Past the guard `rows.map`/`rows.forEach` run — only arrays have them.
    let Value::Array(rows_arr) = &rows else {
        return Err("TypeError: rows.map is not a function".to_string());
    };

    // `String(row[i] || "").length` per cell — UTF-16 units. `row[i]` throws on
    // null/undefined rows; other non-arrays index as objects/primitives.
    let mut col_widths: Vec<f64> = Vec::with_capacity(headers.len());
    for (i, h) in headers.iter().enumerate() {
        let mut data_max = f64::NEG_INFINITY;
        for row in rows_arr {
            let s = cell_text(js_index(row, i)?);
            data_max = data_max.max(utf16_len(&s) as f64);
        }
        col_widths.push((utf16_len(h) as f64).max(data_max));
    }

    let header_row = headers
        .iter()
        .enumerate()
        .map(|(i, h)| js_pad_end(h, col_widths[i]))
        .collect::<Vec<_>>()
        .join(" │ ");
    console_line(stdout, &format!("{C_BOLD}{header_row}{C_RESET}"));

    let separator = col_widths
        .iter()
        .map(|w| js_repeat("─", *w).unwrap_or_default())
        .collect::<Vec<_>>()
        .join("─┼─");
    console_line(stdout, &format!("{C_DIM}{separator}{C_RESET}"));

    // `rows.forEach(row => row.map(...))` — `row.map` throws on non-arrays.
    for row in rows_arr {
        if is_undef(row) {
            return Err(
                "TypeError: Cannot read properties of undefined (reading 'map')".to_string(),
            );
        }
        let Value::Array(cells) = row else {
            if matches!(row, Value::Null) {
                return Err("TypeError: Cannot read properties of null (reading 'map')".to_string());
            }
            return Err("TypeError: row.map is not a function".to_string());
        };
        let row_str = cells
            .iter()
            .enumerate()
            .map(|(i, cell)| {
                let s = cell_text(Some(cell.clone()));
                // JS `colWidths[i]` is `undefined` for cells past the header
                // count → `padEnd(undefined)` leaves the string unchanged.
                js_pad_end(&s, col_widths.get(i).copied().unwrap_or(f64::NAN))
            })
            .collect::<Vec<_>>()
            .join(" │ ");
        console_line(stdout, &row_str);
    }
    Ok(undef())
}

/// Port of `showStatus` (`src/cli/utils/display.js:114`).
pub fn show_status_port(
    message: String,
    r#type: Option<String>,
    stdout: &mut String,
) -> Result<(), String> {
    // `type = "info"` default; `COLORS[type] || COLORS.info`, `symbols[type] || symbols.info`.
    let t = r#type.as_deref().unwrap_or("info");
    let symbol = match t {
        "success" => "✓",
        "error" => "✗",
        "warning" => "⚠",
        _ => "ℹ",
    };
    let color = color_for(t);
    console_line(stdout, &format!("{color}{symbol} {message}{C_RESET}"));
    Ok(())
}

/// Port of `showHeader` (`src/cli/utils/display.js:140`).
pub fn show_header_port(
    title: String,
    subtitle: String,
    stdout: &mut String,
) -> Result<(), String> {
    console_line(stdout, &format!("\n{}", "=".repeat(60)));
    console_line(stdout, &format!("  {C_BRIGHT}{C_CYAN}{title}{C_RESET}"));
    if !subtitle.is_empty() {
        console_line(stdout, &format!("  {C_DIM}{subtitle}{C_RESET}"));
    }
    console_line(stdout, &format!("{}\n", "=".repeat(60)));
    Ok(())
}

/// Pure core of `getEndpoint` (`src/cli/utils/endpoint.js:13-21`):
/// `result.success && result.data?.enabled === true` (strict), publicUrl
/// `result.success ? data?.publicUrl : ""`, `tunnelEnabled && publicUrl`
/// (truthiness) → `${publicUrl}/v1` else localhost `${port}` via `String()`.
/// The HTTP fetch (`api.getTunnelStatus`) is not done here; `result` is injected.
pub fn shape_endpoint(result: &Value, port: f64) -> Value {
    let success = js_values::js::prop(result, "success").is_some_and(js_truthy);
    let data = js_values::js::prop(result, "data");
    let tunnel_enabled = success
        && matches!(
            data.and_then(|d| js_values::js::prop(d, "enabled")),
            Some(Value::Bool(true))
        );
    let public_url: Option<&Value> = if success {
        data.and_then(|d| js_values::js::prop(d, "publicUrl"))
    } else {
        None
    };
    let public_truthy =
        public_url.is_some_and(|v| !js_values::js::is_undefined(v) && js_values::js::js_truthy(v));
    let endpoint = if tunnel_enabled && public_truthy {
        format!("{}/v1", js_values::js::js_to_string(public_url.unwrap()))
    } else {
        format!(
            "http://localhost:{}/v1",
            js_values::js::number_to_string(port)
        )
    };
    serde_json::json!({"endpoint": endpoint, "tunnelEnabled": tunnel_enabled})
}

/// Pure core of `getEndpointColored` (`endpoint.js:27-30`): green-wrap iff
/// `tunnelEnabled` truthy (`COLORS.green/reset`).
pub fn shape_endpoint_colored(shaped: &Value) -> String {
    let endpoint = shaped
        .get("endpoint")
        .map(js_values::js::js_to_string)
        .unwrap_or_default();
    if js_truthy(shaped.get("tunnelEnabled").unwrap_or(&Value::Null)) {
        format!("\x1b[32m{}\x1b[0m", endpoint)
    } else {
        endpoint
    }
}

/// `getEndpoint` — the `api.getTunnelStatus()` HTTP fetch is not done here;
pub fn get_endpoint(_port: f64) -> Result<serde_json::Value, String> {
    Err("getEndpoint calls api.getTunnelStatus (HTTP) — not done in this crate".to_string())
}

/// `getEndpointColored` — fetches via `getEndpoint` (HTTP);
pub fn get_endpoint_colored(_port: f64) -> Result<String, String> {
    Err("getEndpointColored calls getEndpoint (HTTP) — not done in this crate".to_string())
}

/// Port of `truncate` (`src/cli/utils/format.js:7`).
pub fn truncate(text: String, max_length: f64) -> Result<String, String> {
    let units = js_values::utf16::units(&text);
    // `!text || text.length <= maxLength` → return text unchanged.
    if units.is_empty() || (units.len() as f64) <= max_length {
        return Ok(text);
    }
    // `text.substring(0, maxLength - 3) + "..."` — UTF-16 units.
    Ok(format!(
        "{}...",
        js_substring(&units, 0.0, max_length - 3.0)
    ))
}

/// Port of `maskKey` (`src/cli/utils/format.js:19`). Returns the result as UTF-16
/// code units: `substring` can split a surrogate pair, so the JS string may be
/// ill-formed — a Rust `String` cannot hold it (the wire path emits tag 4).
pub fn mask_key(key: String) -> Result<Vec<u16>, String> {
    let units = js_values::utf16::units(&key);
    if units.is_empty() || units.len() < 8 {
        return Ok("***".encode_utf16().collect());
    }
    let len = units.len();
    let mut out = Vec::with_capacity(len);
    out.extend_from_slice(&units[..4]);
    out.extend(std::iter::repeat_n(b'*' as u16, len - 8));
    out.extend_from_slice(&units[len - 4..]);
    Ok(out)
}

// ---------- JS Date ----------

/// ECMAScript time range: `abs(ms) <= 8.64e15`.
const MAX_DATE_MS: f64 = 8_640_000_000_000_000.0;

/// Howard Hinnant's `days_from_civil` — days since 1970-01-01, proleptic
/// Gregorian calendar, astronomical year numbering (year 0 = 1 BC).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// Inverse of `days_from_civil` → (year, month, day).
fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// `new Date(v)` → ms since epoch, `None` where JS gives Invalid Date.
fn js_date_ms(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => js_time_clip(n.as_f64()?),
        Value::Bool(b) => js_time_clip(if *b { 1.0 } else { 0.0 }),
        Value::Null => js_time_clip(0.0),
        Value::String(s) => parse_js_date_str(s),
        Value::Array(_) => {
            // ToPrimitive → Array.prototype.toString (`,`-join) → parse as string.
            parse_js_date_str(&js_to_string(v))
        }
        Value::Object(_) => {
            if let Some(n) = js_values::js::as_number(v) {
                return js_time_clip(n);
            }
            if let Some(units) = js_values::js::string_units(v) {
                return parse_js_date_str(&String::from_utf16_lossy(&units));
            }
            if is_undef(v) {
                return None; // ToNumber(undefined) = NaN → Invalid Date
            }
            // Plain object → ToPrimitive → "[object Object]" → Date.parse fails.
            None
        }
    }
}

/// `TimeClip`: ToIntegerOrInfinity then range-check ±8.64e15.
fn js_time_clip(t: f64) -> Option<f64> {
    if !t.is_finite() {
        return None;
    }
    let t = t.trunc();
    if t.abs() > MAX_DATE_MS {
        return None;
    }
    Some(t)
}

struct Cursor<'a> {
    s: &'a [u8],
    i: usize,
}

impl<'a> Cursor<'a> {
    fn new(s: &'a str) -> Self {
        Self {
            s: s.as_bytes(),
            i: 0,
        }
    }
    fn peek(&self) -> Option<u8> {
        self.s.get(self.i).copied()
    }
    fn eat(&mut self, c: u8) -> bool {
        if self.peek() == Some(c) {
            self.i += 1;
            true
        } else {
            false
        }
    }
    fn digits(&mut self, max: usize) -> Option<(i64, usize)> {
        let start = self.i;
        let mut v: i64 = 0;
        let mut n = 0;
        while n < max
            && let Some(c) = self.peek()
            && c.is_ascii_digit()
        {
            v = v * 10 + (c - b'0') as i64;
            self.i += 1;
            n += 1;
        }
        if n == 0 {
            None
        } else {
            Some((v, self.i - start))
        }
    }
    fn skip_spaces(&mut self) {
        while self.peek() == Some(b' ') {
            self.i += 1;
        }
    }
    fn done(&self) -> bool {
        self.i >= self.s.len()
    }
}

/// Parse `HH:MM[:SS[.fff]]` plus optional zone (`Z` or `±HH[:MM]`/`±HHMM`/`±HH`).
/// Returns (ms_of_day, tz_offset_ms) where offset is what must be *subtracted*
/// to get UTC (e.g. +05:30 → +19800000). `None` offset → caller treats as local
/// (UTC under the recorder's `TZ=UTC`).
fn parse_time_part(c: &mut Cursor) -> Option<(i64, Option<i64>)> {
    let (hh, _) = c.digits(2)?;
    if !c.eat(b':') {
        return None;
    }
    let (mm, _) = c.digits(2)?;
    let mut ss = 0i64;
    let mut ms = 0i64;
    if c.eat(b':') {
        let (s, _) = c.digits(2)?;
        ss = s;
        if c.eat(b'.') {
            // Fractional seconds: take up to 3 digits, pad right to ms.
            let mut frac = 0i64;
            let mut n = 0;
            while n < 3
                && let Some(ch) = c.peek()
                && ch.is_ascii_digit()
            {
                frac = frac * 10 + (ch - b'0') as i64;
                c.i += 1;
                n += 1;
            }
            while n < 3 {
                frac *= 10;
                n += 1;
            }
            // Extra digits beyond ms are truncated, not rounded (V8 does the same).
            while let Some(ch) = c.peek() {
                if ch.is_ascii_digit() {
                    c.i += 1;
                } else {
                    break;
                }
            }
            ms = frac;
        }
    }
    // Optional zone.
    let mut tz: Option<i64> = None;
    match c.peek() {
        Some(b'Z') | Some(b'z') => {
            c.i += 1;
            tz = Some(0);
        }
        Some(b'+') | Some(b'-') => {
            let sign = if c.peek() == Some(b'+') { 1i64 } else { -1i64 };
            c.i += 1;
            let (zh, _) = c.digits(2)?;
            let mut off_min = zh * 60;
            if c.eat(b':') {
                let (zm, _) = c.digits(2)?;
                off_min += zm;
            } else {
                // ±HHMM or ±HH
                if let Some((rest, nd)) = c.digits(2)
                    && nd == 2
                {
                    off_min += rest;
                }
            }
            tz = Some(sign * off_min * 60_000);
        }
        _ => {}
    }
    // V8 rejects hour > 24, minute/second > 59; hour==24 requires mm==ss==0.
    if hh > 24 || mm > 59 || ss > 59 || (hh == 24 && (mm != 0 || ss != 0)) {
        return None;
    }
    let t = ((hh * 60 + mm) * 60 + ss) * 1000 + ms;
    Some((t, tz))
}

/// ISO-style and numeric date forms: `YYYY`, `YYYY-MM`, `YYYY-MM-DD`,
/// `YYYY/MM/DD`, `M/D/YYYY`, `M/D/YY` (and `.` separators), optional
/// `T`/space time and zone. Returns UTC ms, or `None` for Invalid Date.
///
/// Local-vs-UTC date-only rules don't matter numerically here: the port has
/// no tz database and treats every *local* component as UTC, which is what the
/// recorder's `TZ=UTC` makes the JS original do too.
fn parse_iso_like(s: &str) -> Option<f64> {
    let mut c = Cursor::new(s);
    let mut sign = 1i64;
    if c.peek() == Some(b'+') {
        c.i += 1;
    } else if c.peek() == Some(b'-') {
        sign = -1;
        c.i += 1;
    }
    let (first, fdigits) = c.digits(6)?;

    let mut year: i64;
    let mut month = 1i64;
    let mut day = 1i64;

    if c.done() {
        // Bare number (V8-probed): exactly 4 digits is an ISO year; else
        // 0 → 2000, 1-12 → that month of 2001, 13-31 → Invalid, 32-99 →
        // pivot year, ≥100 → literal year, >6 digits → Invalid.
        if sign != 1 || fdigits > 6 || (13..=31).contains(&first) {
            return None;
        }
        if fdigits == 4 || first >= 100 {
            year = first;
        } else if first == 0 {
            year = 2000;
        } else if first <= 12 {
            year = 2001;
            month = first;
        } else {
            year = first + if first < 50 { 2000 } else { 1900 };
        }
    } else {
        let sep = c.peek()?;
        if !matches!(sep, b'-' | b'/' | b'.') {
            return None;
        }
        c.i += 1;
        let (second, sdigits) = c.digits(6)?;
        // V8 (probed): the separator does not decide field order — the
        // first field does. First >31 (or 4+ digits, or 0) is a year
        // (`2024-01-15`, `99-01-01` → 1999, `32/1` → 2032); first 1-12 is
        // a US month (`1-2-3` → 2003-01-02, `5-1-2024` → May 1, `1/2` →
        // 2001-01-02); first 13-31 is Invalid (`31-12-2024`, `15/01/2024`).
        let year_first = fdigits >= 4 || first > 31 || first == 0;
        if !c.eat(sep) {
            if year_first {
                // `YYYY-MM` / `YYYY/MM` / `32/1`: day = 1, pivot small years.
                year = sign * first;
                if sign == 1 && (32..100).contains(&year) {
                    year += if year < 50 { 2000 } else { 1900 };
                } else if year == 0 && fdigits < 4 {
                    year = 2000;
                }
                month = second;
            } else if (1..=12).contains(&first) && sdigits <= 2 {
                // `M/D` of 2001 (`2/30` overflows to Mar 2; day >31 Invalid).
                if !(1..=31).contains(&second) {
                    return None;
                }
                year = 2001;
                month = first;
                day = second;
            } else {
                return None;
            }
        } else {
            // Third component: up to 6 digits (year in `M/D/YYYY`, day in
            // `Y-M-D`).
            let (third, _) = c.digits(6)?;
            if year_first {
                year = sign * first;
                if sign == 1 && (32..100).contains(&year) {
                    year += if year < 50 { 2000 } else { 1900 };
                }
                month = second;
                day = third;
            } else if (1..=12).contains(&first) {
                // US `M/D/Y` — first was the month, third the year.
                month = first;
                day = second;
                year = third;
                if year < 100 {
                    year += if year < 50 { 2000 } else { 1900 };
                }
            } else {
                return None;
            }
        }
    }

    // Optional time: 'T'/'t' or whitespace, then HH:MM[:SS[.fff]] + zone.
    let mut time_ms: i64 = 0;
    let mut tz_off: Option<i64> = None;
    if !c.done() {
        if c.eat(b'T') || c.eat(b't') {
            // 'T' separator — a time part must follow.
            let (t, tz) = parse_time_part(&mut c)?;
            time_ms = t;
            tz_off = tz;
        } else if c.peek() == Some(b' ') {
            c.skip_spaces();
            if !c.done() {
                let (t, tz) = parse_time_part(&mut c)?;
                time_ms = t;
                tz_off = tz;
            }
        } else {
            return None;
        }
    }
    if !c.done() {
        return None;
    }
    if !(1..=12).contains(&month) {
        return None;
    }
    // `day` may overflow into the next month (V8 normalizes, e.g. Feb 30).
    let ms = days_from_civil(year, month, day) * 86_400_000 + time_ms - tz_off.unwrap_or(0);
    if ms.abs() as f64 > MAX_DATE_MS {
        return None;
    }
    Some(ms as f64)
}

/// Month-name forms: `Jan 15 2024`, `15 Jan 2024`, `January 15, 2024`, … → local.
fn parse_month_name(s: &str) -> Option<f64> {
    const MONTHS: [&str; 12] = [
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
    let month_of = |tok: &str| -> Option<i64> {
        let t = tok.to_lowercase();
        if t.len() < 3 {
            return None;
        }
        MONTHS
            .iter()
            .position(|m| m.starts_with(&t))
            .map(|i| i as i64 + 1)
    };
    let tokens: Vec<&str> = s
        .split([' ', ',', '\t', '-', '/', '.'])
        .filter(|t| !t.is_empty())
        .collect();
    // "Mon D YYYY" / "D Mon YYYY" / "YYYY Mon D", plus the yearless
    // "Mon D" / "D Mon" (2001) and dayless "Mon YYYY" / "YYYY Mon"
    // forms V8 accepts (`dec-25`, `Dec 25`, `25 Dec`, `Jan 2024`).
    let (month, day, year) = match tokens.len() {
        3 => {
            if let Some(m) = month_of(tokens[0]) {
                (m, tokens[1].parse().ok()?, tokens[2].parse().ok()?)
            } else {
                let m = month_of(tokens[1])?;
                let a: i64 = tokens[0].parse().ok()?;
                let b: i64 = tokens[2].parse().ok()?;
                if a > 31 {
                    (m, b, a) // "YYYY Mon D"
                } else {
                    (m, a, b) // "D Mon YYYY"
                }
            }
        }
        2 => {
            if let Some(m) = month_of(tokens[0]) {
                let n: i64 = tokens[1].parse().ok()?;
                if n > 31 { (m, 1, n) } else { (m, n, 2001) }
            } else {
                let m = month_of(tokens[1])?;
                let n: i64 = tokens[0].parse().ok()?;
                if n > 31 { (m, 1, n) } else { (m, n, 2001) }
            }
        }
        _ => return None,
    };
    let year = if (0..100).contains(&year) {
        year + if year < 50 { 2000 } else { 1900 }
    } else {
        year
    };
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let ms = days_from_civil(year, month, day) * 86_400_000;
    if ms.abs() as f64 > MAX_DATE_MS {
        return None;
    }
    Some(ms as f64)
}

/// V8's legacy `Date.parse` fallback for a lone number after skipped
/// junk (`key_name-1`, `a,1`, `foo-12`, `n-32`, `a,32`): exactly one
/// ASCII-digit run, at the end, preceded by `-`, `,` or space (or the
/// whole string). The number follows the bare-number rules: 0 → 2000,
/// 1-12 → that month of 2001, 13-31 → Invalid (`key_name-13`), 32-99 →
/// pivot year, ≥100 → literal year, >6 digits → Invalid. All probed
/// against Node/V8. Residual: V8's legacy grammar is
/// implementation-defined and unbounded (ECMA-262 mandates only the ISO
/// form); forms with embedded times/zones after junk, or junk after the
/// date, are not covered here — the structured forms are handled by
/// `parse_iso_like`/`parse_month_name` above.
fn parse_v8_legacy(s: &str) -> Option<f64> {
    let bytes = s.as_bytes();
    // Exactly one ASCII-digit run in the whole string, at the end:
    // `"key_name-1key_name-1"` has two runs and V8 rejects it.
    let mut runs = 0usize;
    let mut run_start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() {
            if runs == 0 {
                run_start = i;
            }
            runs += 1;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
        } else {
            i += 1;
        }
    }
    if runs != 1 {
        return None;
    }
    let digits = &s[run_start..];
    if digits.len() > 6 || run_start + digits.len() != bytes.len() {
        return None;
    }
    let n: i64 = digits.parse().ok()?;
    if (13..=31).contains(&n) {
        return None;
    }
    if run_start > 0 && !matches!(bytes[run_start - 1], b'-' | b',' | b' ') {
        return None;
    }
    let (year, month) = if n == 0 {
        (2000, 1)
    } else if n <= 12 {
        (2001, n)
    } else if n < 100 {
        (n + if n < 50 { 2000 } else { 1900 }, 1)
    } else {
        (n, 1)
    };
    // Local components → UTC ms (recorder runs `TZ=UTC` semantics in the port).
    let ms = days_from_civil(year, month, 1) * 86_400_000;
    if ms.abs() as f64 > MAX_DATE_MS {
        return None;
    }
    Some(ms as f64)
}

/// Space-separated numeric dates V8 accepts (`2024 01 15`, `01 15 2024`,
/// `1 2` → 2001-01-02, `2024 1`): same field-order rules as
/// `parse_iso_like`. A trailing `HH:MM` token is a time, not a field.
fn parse_space_numeric(s: &str) -> Option<f64> {
    let tokens: Vec<&str> = s.split_whitespace().collect();
    if !(2..=3).contains(&tokens.len()) {
        return None;
    }
    let mut nums: Vec<i64> = Vec::new();
    for t in &tokens {
        if t.contains(':') {
            break;
        }
        nums.push(t.parse().ok()?);
    }
    if nums.len() != tokens.len() {
        return None; // time suffixes go through parse_iso_like forms
    }
    let (year, month, day) = match nums.len() {
        2 => {
            let (a, b) = (nums[0], nums[1]);
            if a > 31 || a == 0 {
                (
                    if a == 0 {
                        2000
                    } else if a < 100 {
                        a + if a < 50 { 2000 } else { 1900 }
                    } else {
                        a
                    },
                    b,
                    1,
                )
            } else if (1..=12).contains(&a) && (1..=31).contains(&b) {
                (2001, a, b)
            } else {
                return None;
            }
        }
        3 => {
            let (a, b, c) = (nums[0], nums[1], nums[2]);
            if a > 31 {
                (
                    if a < 100 {
                        a + if a < 50 { 2000 } else { 1900 }
                    } else {
                        a
                    },
                    b,
                    c,
                )
            } else if (1..=12).contains(&a) {
                (
                    if c < 100 {
                        c + if c < 50 { 2000 } else { 1900 }
                    } else {
                        c
                    },
                    a,
                    b,
                )
            } else {
                return None;
            }
        }
        _ => return None,
    };
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let ms = days_from_civil(year, month, day) * 86_400_000;
    if ms.abs() as f64 > MAX_DATE_MS {
        return None;
    }
    Some(ms as f64)
}

/// `Date.parse` subset — see module docs for the uncovered V8 fallback forms.
fn parse_js_date_str(s: &str) -> Option<f64> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    parse_iso_like(s)
        .or_else(|| parse_month_name(s))
        .or_else(|| parse_space_numeric(s))
        .or_else(|| parse_v8_legacy(s))
}

/// `formatDate` (`src/cli/utils/format.js:33`): local `YYYY-MM-DD HH:mm:ss`.
/// Local getters are reproduced as UTC (see module docs).
pub fn format_date(date: serde_json::Value) -> Result<String, String> {
    let Some(ms) = js_date_ms(&date) else {
        return Ok("Invalid Date".to_string());
    };
    // floor-div for negative ms.
    let days = (ms / 86_400_000.0).floor() as i64;
    let rem = ms - days as f64 * 86_400_000.0;
    let (y, m, d) = civil_from_days(days);
    let hh = (rem / 3_600_000.0) as i64;
    let mm = ((rem % 3_600_000.0) / 60_000.0) as i64;
    let ss = ((rem % 60_000.0) / 1000.0) as i64;
    Ok(format!(
        "{}-{:02}-{:02} {:02}:{:02}:{:02}",
        y, m, d, hh, mm, ss
    ))
}

/// ECMAScript `Number.prototype.toFixed`-style exact helpers are not needed
/// here; `toLocaleString("en-US")` rounds the *shortest round-trip decimal
/// representation* half away from zero at 3 fraction digits (verified against
/// Node: `0.1425` → `"0.143"` though the stored double is < 0.1425).
fn decompose_shortest(ax: f64) -> (String, i64) {
    // `{:e}` → "d[.ddd]e<exp>" — Ryu shortest round-trip digits, same as JS.
    let s = format!("{:e}", ax);
    let (mant, exp) = s.split_once('e').unwrap_or((s.as_str(), "0"));
    let exp10: i64 = exp.parse().unwrap_or(0);
    let digits: String = mant.chars().filter(|c| c.is_ascii_digit()).collect();
    let digits = digits.trim_start_matches('0').to_string();
    let digits = if digits.is_empty() {
        "0".to_string()
    } else {
        digits
    };
    // value = digits_int × 10^(exp10 - frac_len); the decimal point sits after
    // `L + exp10 - frac_len` digits of `digits`.
    let frac_len = mant.find('.').map(|i| mant.len() - i - 1).unwrap_or(0);
    let point_pos = digits.len() as i64 + exp10 - frac_len as i64;
    (digits, point_pos)
}

/// `num.toLocaleString("en-US")`: grouping `,`, max 3 fraction digits
/// (trailing zeros stripped), half-up on the shortest repr, `∞`/`-∞`/`NaN`,
/// `-0` keeps its sign.
fn js_to_locale_enus(x: f64) -> String {
    if x.is_nan() {
        return "NaN".to_string();
    }
    if x.is_infinite() {
        return if x > 0.0 { "∞" } else { "-∞" }.to_string();
    }
    let neg = x.is_sign_negative();
    let ax = x.abs();
    if ax == 0.0 {
        return if neg { "-0" } else { "0" }.to_string();
    }
    let (digits, point_pos) = decompose_shortest(ax);
    let l = digits.len() as i64;
    let pp = point_pos;
    // digit at 10^(-1-k) after the decimal point, k = 0,1,2,…
    let frac_digit = |k: i64| -> u8 {
        let idx = pp + k;
        if idx < 0 || idx >= l {
            0
        } else {
            digits.as_bytes()[idx as usize] - b'0'
        }
    };
    // Kept fraction: 3 digits; round up when the 4th is ≥ 5.
    let mut frac = [frac_digit(0), frac_digit(1), frac_digit(2)];
    let mut int_carry = frac_digit(3) >= 5;
    if int_carry {
        for d in frac.iter_mut().rev() {
            if *d == 9 {
                *d = 0;
            } else {
                *d += 1;
                int_carry = false;
                break;
            }
        }
    }
    // Integer digits: positions j = pp-1 down to 0 (pp<=0 → "0").
    let mut int_digits: Vec<u8> = Vec::new();
    if pp > 0 {
        for j in (0..pp).rev() {
            let idx = pp - 1 - j;
            int_digits.push(if idx >= 0 && idx < l {
                digits.as_bytes()[idx as usize]
            } else {
                b'0'
            });
        }
    } else {
        int_digits.push(b'0');
    }
    if int_carry {
        // Increment the integer decimal string.
        let mut i = int_digits.len();
        loop {
            if i == 0 {
                int_digits.insert(0, b'1');
                break;
            }
            i -= 1;
            if int_digits[i] == b'9' {
                int_digits[i] = b'0';
            } else {
                int_digits[i] += 1;
                break;
            }
        }
    }
    let int_str: String = int_digits.iter().map(|b| *b as char).collect();
    // Group with commas from the right.
    let grouped = if int_str.len() <= 3 {
        int_str
    } else {
        let mut g = String::new();
        for (i, ch) in int_str.chars().enumerate() {
            if i > 0 && (int_str.len() - i).is_multiple_of(3) {
                g.push(',');
            }
            g.push(ch);
        }
        g
    };
    // Fraction: strip trailing zeros; empty → no decimal point.
    let mut frac_len = 3;
    while frac_len > 0 && frac[frac_len - 1] == 0 {
        frac_len -= 1;
    }
    let mut body = grouped;
    if frac_len > 0 {
        body.push('.');
        for d in &frac[..frac_len] {
            body.push((b'0' + d) as char);
        }
    }
    if neg { format!("-{body}") } else { body }
}

/// Port of `formatNumber` (`src/cli/utils/format.js:54`).
pub fn format_number(num: f64) -> Result<String, String> {
    // `typeof num !== "number" || isNaN(num)` → "0".
    if num.is_nan() {
        return Ok("0".to_string());
    }
    Ok(js_to_locale_enus(num))
}

/// Port of `formatBytes` (`src/cli/utils/format.js:66`).
pub fn format_bytes(bytes: f64) -> Result<String, String> {
    if bytes.is_nan() || bytes < 0.0 {
        return Ok("0 B".to_string());
    }
    let units = ["B", "KB", "MB", "GB", "TB"];
    let mut size = bytes;
    let mut idx = 0usize;
    while size >= 1024.0 && idx < units.len() - 1 {
        size /= 1024.0;
        idx += 1;
    }
    // `size.toFixed(2)` — ECMAScript toFixed: exact decimal expansion of the
    // double, half away from zero (ties pick the larger n).
    Ok(format!("{} {}", js_to_fixed(size, 2), units[idx]))
}

/// ECMAScript `Number.prototype.toFixed(f)` — exact binary→decimal expansion,
/// half away from zero; `-0.00` keeps the sign (copied from the proven
/// implementation in `rust/provider-pricing/src/port.rs`).
fn js_to_fixed(x: f64, f: usize) -> String {
    if x.is_nan() {
        return "NaN".into();
    }
    if x.is_infinite() {
        return if x > 0.0 {
            "Infinity".into()
        } else {
            "-Infinity".into()
        };
    }
    if x.abs() >= 1e21 {
        return js_values::js::number_to_string(x);
    }
    // toFixed keeps the sign only when `x < 0` — `(-0).toFixed(2)` is `"0.00"`
    // while `(-0.001).toFixed(2)` is `"-0.00"`.
    let neg = x < 0.0;
    let ax = x.abs();
    let bits = ax.to_bits();
    let raw_exp = ((bits >> 52) & 0x7ff) as i64;
    let frac = bits & ((1u64 << 52) - 1);
    let (m, e) = if raw_exp == 0 {
        (frac, -1074i64)
    } else {
        (frac | (1u64 << 52), raw_exp - 1075)
    };
    let scale: u128 = 10u128.pow(f as u32);
    let cents = if e >= 0 {
        (m as u128) * scale * (1u128 << e as usize)
    } else {
        let num = (m as u128) * scale;
        let k = (-e) as u32;
        if k >= 128 {
            0
        } else {
            let den = 1u128 << k;
            let q = num / den;
            let r = num % den;
            q + u128::from(r >= (den >> 1))
        }
    };
    let dollars = cents / scale;
    let frac_part = cents % scale;
    let body = if f == 0 {
        format!("{dollars}")
    } else {
        format!("{dollars}.{:0width$}", frac_part, width = f)
    };
    if neg { format!("-{body}") } else { body }
}

/// Port of `getRelativeTime` (`src/cli/utils/format.js:88`).
pub fn get_relative_time(date: serde_json::Value) -> Result<String, String> {
    let Some(d_ms) = js_date_ms(&date) else {
        return Ok("Invalid Date".to_string());
    };
    // `new Date()` — pinned under record/diff via --pin-clock.
    let now = pinned::now_ms();
    let diff_ms = now - d_ms;
    let diff_sec = (diff_ms / 1000.0).floor();
    let diff_min = (diff_sec / 60.0).floor();
    let diff_hour = (diff_min / 60.0).floor();
    let diff_day = (diff_hour / 24.0).floor();
    let diff_month = (diff_day / 30.0).floor();
    let diff_year = (diff_day / 365.0).floor();
    let plural = |n: f64, word: &str| -> String {
        format!(
            "{} {}{} ago",
            n as i64,
            word,
            if n > 1.0 { "s" } else { "" }
        )
    };
    if diff_sec < 60.0 {
        Ok("just now".to_string())
    } else if diff_min < 60.0 {
        Ok(plural(diff_min, "minute"))
    } else if diff_hour < 24.0 {
        Ok(plural(diff_hour, "hour"))
    } else if diff_day < 30.0 {
        Ok(plural(diff_day, "day"))
    } else if diff_month < 12.0 {
        Ok(plural(diff_month, "month"))
    } else {
        Ok(plural(diff_year, "year"))
    }
}

/// The pinned clock (`record --pin-clock` writes `src/port/pinned.rs`).
use crate::pinned;

/// Read one line from stdin (without the trailing newline). `None` on EOF.
/// The lock is kept in a static so its read buffer survives between lines
/// (a fresh `StdinLock` per call would drop buffered piped input).
fn read_stdin_line() -> Option<String> {
    use std::io::BufRead as _;
    use std::sync::{Mutex, OnceLock};
    // `std::io::Stdin` handles share one global buffered reader, so a
    // fresh lock per line still preserves buffered piped input; the mutex
    // only serializes concurrent prompt calls.
    static STDIN: OnceLock<Mutex<()>> = OnceLock::new();
    let lock = STDIN.get_or_init(|| Mutex::new(()));
    let mut line = String::new();
    let _guard = lock.lock().ok()?;
    let mut stdin = std::io::stdin().lock();
    match stdin.read_line(&mut line) {
        Ok(0) => None,
        Ok(_) => Some(line.trim_end_matches(['\n', '\r']).to_string()),
        Err(_) => None,
    }
}

/// Append `block` to the captured `stdout` and also print it to real stdout.
fn echo_block(stdout: &mut String, block: &str) {
    use std::io::Write as _;
    stdout.push_str(block);
    print!("{block}");
    let _ = std::io::stdout().flush();
}

/// Port of `prompt` (`src/cli/utils/input.js:49`): print the question, read
/// one stdin line, return it trimmed (empty string on EOF).
pub fn prompt(question: serde_json::Value) -> Result<serde_json::Value, String> {
    use std::io::Write as _;
    let q = js_to_string(&question);
    print!("{q}");
    let _ = std::io::stdout().flush();
    Ok(Value::String(
        read_stdin_line().unwrap_or_default().trim().to_string(),
    ))
}

/// Port of `select` (`src/cli/utils/input.js:59`): list options, then loop on
/// `prompt` until a valid 1-based number is entered.
pub fn select(
    question: serde_json::Value,
    options: serde_json::Value,
    stdout: &mut String,
) -> Result<serde_json::Value, String> {
    let opts: Vec<Value> = match &options {
        Value::Array(a) => a.clone(),
        _ => Vec::new(),
    };
    let mut block = format!("{}\n", js_to_string(&question));
    for (i, opt) in opts.iter().enumerate() {
        let label = match opt {
            Value::Object(_) => opt
                .get("label")
                .and_then(|v| {
                    if let Value::String(s) = v {
                        Some(s.clone())
                    } else {
                        None
                    }
                })
                .unwrap_or_else(|| js_to_string(opt)),
            _ => js_to_string(opt),
        };
        block.push_str(&format!("  {}. {}\n", i + 1, label));
    }
    echo_block(stdout, &block);
    loop {
        echo_block(stdout, "\nSelect option (number): ");
        let Some(answer) = read_stdin_line() else {
            return Err("stdin closed".to_string());
        };
        if let Some(idx) = parse_select_answer(&answer, opts.len()) {
            return Ok(Value::from(idx as i64));
        }
        echo_block(
            stdout,
            &format!(
                "Invalid selection. Please enter a number between 1 and {}\n",
                opts.len()
            ),
        );
    }
}

/// Port of `confirm` (`src/cli/utils/input.js:70`): loop asking
/// `QUESTION (y/n): ` until `parse_confirm_answer` accepts the answer.
pub fn confirm(
    question: serde_json::Value,
    stdout: &mut String,
) -> Result<serde_json::Value, String> {
    loop {
        echo_block(stdout, &format!("{} (y/n): ", js_to_string(&question)));
        let Some(answer) = read_stdin_line() else {
            return Err("stdin closed".to_string());
        };
        if let Some(v) = parse_confirm_answer(answer.trim()) {
            return Ok(Value::Bool(v));
        }
        echo_block(stdout, "Please answer 'y' or 'n'\n");
    }
}

/// Port of `pause` (`src/cli/utils/input.js:80`): print the message, read one
/// line (content ignored), return null.
pub fn pause(message: Option<String>) -> Result<serde_json::Value, String> {
    use std::io::Write as _;
    let msg = message.unwrap_or_else(|| "Press Enter to continue...".to_string());
    print!("{msg}");
    let _ = std::io::stdout().flush();
    let _ = read_stdin_line();
    Ok(Value::Null)
}

/// Port of `selectMenu` (`src/cli/utils/input.js:92`): numbered-list menu over
/// stdin lines. ponytail: arrow-key raw mode deferred — add a raw-mode TTY
/// loop when an interactive terminal driver is wired up.
pub fn select_menu(
    title: serde_json::Value,
    items: serde_json::Value,
    default_index: Option<f64>,
    subtitle: Option<String>,
    header_content: Option<String>,
    breadcrumb: Option<serde_json::Value>,
    stdout: &mut String,
) -> Result<serde_json::Value, String> {
    use std::io::IsTerminal as _;
    if !std::io::stdin().is_terminal() {
        return Ok(Value::from(-1));
    }
    let default_idx = default_index.unwrap_or(0.0) as usize;
    let item_vals: Vec<Value> = match &items {
        Value::Array(a) => a.clone(),
        _ => Vec::new(),
    };
    let label_of = |item: &Value| -> String {
        match item {
            Value::Object(_) => item
                .get("label")
                .and_then(|v| {
                    if let Value::String(s) = v {
                        Some(s.clone())
                    } else {
                        None
                    }
                })
                .unwrap_or_else(|| js_to_string(item)),
            _ => js_to_string(item),
        }
    };
    let mut block = String::new();
    block.push_str(&format!("\n{}\n", "=".repeat(40)));
    block.push_str(&format!("  {}\n", js_to_string(&title)));
    if let Some(s) = &subtitle
        && !s.is_empty()
    {
        block.push_str(&format!("  {s}\n"));
    }
    block.push_str(&format!("{}\n", "=".repeat(40)));
    if let Some(Value::Array(crumb)) = &breadcrumb
        && !crumb.is_empty()
    {
        let joined = crumb
            .iter()
            .map(js_to_string)
            .collect::<Vec<_>>()
            .join(" > ");
        block.push_str(&format!("  {joined}\n"));
    }
    block.push('\n');
    if let Some(h) = &header_content
        && !h.is_empty()
    {
        block.push_str(&format!("{h}\n\n"));
    }
    for (i, item) in item_vals.iter().enumerate() {
        block.push_str(&format!("  {}. {}\n", i + 1, label_of(item)));
    }
    echo_block(stdout, &block);
    if item_vals.is_empty() {
        return Ok(Value::from(-1));
    }
    loop {
        echo_block(stdout, "Select option (number): ");
        let Some(answer) = read_stdin_line() else {
            return Ok(Value::from(-1));
        };
        let t = answer.trim();
        if t.is_empty() {
            return Ok(Value::from((default_idx.min(item_vals.len() - 1)) as i64));
        }
        if let Some(idx) = parse_select_answer(t, item_vals.len()) {
            return Ok(Value::from(idx as i64));
        }
        echo_block(
            stdout,
            &format!(
                "Invalid selection. Please enter a number between 1 and {}\n",
                item_vals.len()
            ),
        );
    }
}

/// Port of `getPidFilePath` (`src/cli/utils/launcherProcess.js:19`):
/// `path.join(dataDir, "launcher.pid")` — platform path semantics.
pub fn get_pid_file_path(data_dir: serde_json::Value) -> Result<serde_json::Value, String> {
    let Some(dir) = js_string_arg(&data_dir) else {
        // Node `path.join` ERR_INVALID_ARG_TYPE shape (corpus-pinned).
        let received = match &data_dir {
            Value::Number(n) => format!(
                "type number ({})",
                js_values::js::number_to_string(n.as_f64().unwrap_or(f64::NAN))
            ),
            Value::Bool(b) => format!("type boolean ({b})"),
            Value::Array(_) => "an instance of Array".to_string(),
            Value::Null => "null".to_string(),
            _ => "an instance of Object".to_string(),
        };
        return Err(format!(
            "TypeError: The \"path\" argument must be of type string. Received {received}"
        ));
    };
    for part in [&dir, "launcher.pid"] {
        if part.contains('\0') {
            return Err("TypeError: Path must be a string without null bytes".to_string());
        }
    }
    // `path.join` uses the platform separator and collapses `.`/`..`/repeated
    // separators; `join("", "x")` → `"x"`.
    #[cfg(windows)]
    let joined = if dir.is_empty() {
        "launcher.pid".to_string()
    } else {
        normalize_win_path(&format!("{dir}\\launcher.pid"))
    };
    #[cfg(not(windows))]
    let joined = if dir.is_empty() {
        "launcher.pid".to_string()
    } else {
        normalize_posix_path(&format!("{dir}/launcher.pid"))
    };
    Ok(Value::String(joined))
}

/// `path.win32.normalize` for the `path.join(dataDir, "launcher.pid")`
/// string (`launcherProcess.js:19-21` — `path.join(dataDir,
/// "launcher.pid")` with platform semantics; oracle bodies are disabled
/// shims, so Node's `path.win32` is the reference). Root handling probed
/// against Node: UNC `\\server\share\…` (`..` cannot escape the share,
/// `\\server` alone makes `launcher.pid` the share → trailing `\`),
/// device roots `\\?\…`/`\\.\…`, drive-absolute `C:\…`, drive-relative
/// `C:foo`/`C:..\foo` (leading `..` kept), rooted `\foo` (`..` dropped),
/// relative paths (`..` kept), and a leading segment containing `:`
/// without being a drive (`1:\foo` → `.\1:\foo\launcher.pid`).
#[cfg(any(windows, test))]
fn normalize_win_path(p: &str) -> String {
    let is_sep = |c: u8| c == b'\\' || c == b'/';
    let b = p.as_bytes();
    // Resolve `.`/`..` in body segments; `..` pops a normal segment,
    // is dropped when `allow_up` is false (absolute roots), else kept.
    fn resolve<'a>(segs: impl Iterator<Item = &'a str>, allow_up: bool) -> Vec<&'a str> {
        let mut out: Vec<&str> = Vec::new();
        for seg in segs {
            match seg {
                "" | "." => {}
                ".." => {
                    if out.last().is_some_and(|&l| l != "..") {
                        out.pop();
                    } else if allow_up {
                        out.push("..");
                    }
                }
                s => out.push(s),
            }
        }
        out
    }
    fn segs(rest: &str) -> std::str::Split<'_, [char; 2]> {
        rest.split(['\\', '/'])
    }
    if b.len() >= 2 && is_sep(b[0]) && is_sep(b[1]) && !(b.len() >= 3 && is_sep(b[2])) {
        // UNC or device root.
        if b.len() >= 4 && (b[2] == b'?' || b[2] == b'.') && is_sep(b[3]) {
            let root = format!("\\\\{}\\", b[2] as char);
            let body = resolve(segs(&p[4..]), false).join("\\");
            return format!("{root}{body}");
        }
        let parts: Vec<&str> = segs(&p[2..]).filter(|s| !s.is_empty()).collect();
        if parts.len() >= 2 {
            let root = format!("\\\\{}\\{}\\", parts[0], parts[1]);
            let body = resolve(parts[2..].iter().copied(), false).join("\\");
            // Empty body = the share root itself, which keeps its
            // trailing separator (`\\server\launcher.pid\`).
            return format!("{root}{body}");
        }
        // `\\server` with nothing after: Node normalizes to `\server`.
        return format!("\\{}", parts.first().copied().unwrap_or(""));
    }
    if b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic() {
        let drive = &p[..2];
        let rooted = b.len() >= 3 && is_sep(b[2]);
        let body = resolve(segs(&p[2..]), !rooted).join("\\");
        return if rooted {
            format!("{drive}\\{body}")
        } else if body.is_empty() {
            format!("{drive}.")
        } else {
            format!("{drive}{body}")
        };
    }
    if !b.is_empty() && is_sep(b[0]) {
        let body = resolve(segs(p), false).join("\\");
        return format!("\\{body}");
    }
    let body_segs = resolve(segs(p), true);
    let body = body_segs.join("\\");
    if body.is_empty() {
        ".".to_string()
    } else if body_segs.first().is_some_and(|s| s.contains(':')) {
        // `1:\foo` is not a drive; Node prefixes `.\` so it stays relative.
        format!(".\\{body}")
    } else {
        body
    }
}

/// `path.join`/`path.normalize` on POSIX: collapse `//`, resolve `.` and `..`.
#[cfg(not(windows))]
fn normalize_posix_path(p: &str) -> String {
    let absolute = p.starts_with('/');
    let mut out: Vec<&str> = Vec::new();
    for seg in p.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if out.last().is_some_and(|&l| l != "..") {
                    out.pop();
                } else if !absolute {
                    out.push("..");
                }
            }
            s => out.push(s),
        }
    }
    let joined = out.join("/");
    if absolute {
        if joined.is_empty() {
            "/".to_string()
        } else {
            format!("/{joined}")
        }
    } else if joined.is_empty() {
        ".".to_string()
    } else {
        joined
    }
}

/// `Number.isSafeInteger(v) && v > 0 ? v : null` (`launcherProcess.js:22`):
/// strict number type — `"5"`/bool/null → null; 1.0 ok; 2^53 and negatives null.
fn to_pid(v: Option<&Value>) -> Option<i64> {
    match v {
        Some(Value::Number(n)) => n
            .as_f64()
            .filter(|f| f.fract() == 0.0 && f.abs() <= 9_007_199_254_740_991.0 && *f > 0.0)
            .map(|f| f as i64),
        _ => None,
    }
}

/// Pure core of `readPidRecord` (`launcherProcess.js:39-55`): JSON text in,
/// validated record or null out. `!parsed || typeof !== "object"` → null
/// (arrays pass the typeof check in JS but have no cliPid → null anyway);
/// `cliPid` via `toPid`, `exe` must be a non-empty string (`!parsed.exe` —
/// 0/""/false fail too), `serverPid=toPid`, `port` safe-int (any sign) else null.
/// File read is done in `read_pid_record`.
pub fn parse_pid_record(text: &str) -> Option<Value> {
    let parsed: Value = serde_json::from_str(text).ok()?;
    if !parsed.is_object() {
        return None;
    }
    let cli_pid = to_pid(parsed.get("cliPid"))?;
    let exe = js_string_arg(parsed.get("exe").unwrap_or(&Value::Null))?;
    if exe.is_empty() {
        return None;
    }
    let port = match parsed.get("port") {
        Some(Value::Number(n)) => n
            .as_i64()
            .filter(|i| i.unsigned_abs() <= 9_007_199_254_740_991)
            .or_else(|| {
                n.as_f64()
                    .filter(|f| f.fract() == 0.0 && f.abs() <= 9_007_199_254_740_991.0)
                    .map(|f| f as i64)
                    .filter(|i| (*i as f64) == f64::from(i32::MIN) || true)
            })
            .map(serde_json::Value::from),
        _ => None,
    };
    Some(serde_json::json!({
        "cliPid": cli_pid,
        "serverPid": to_pid(parsed.get("serverPid")),
        "port": port,
        "exe": exe,
    }))
}

/// `readPidRecord` (`launcherProcess.js:41`): non-string path or any read
/// error → `Ok(None)` (the original swallows read/parse errors to null);
/// otherwise the validated record via [`parse_pid_record`].
pub fn read_pid_record(file: serde_json::Value) -> Result<Option<serde_json::Value>, String> {
    let Some(path) = js_string_arg(&file) else {
        return Ok(None);
    };
    match std::fs::read_to_string(&path) {
        Ok(text) => Ok(parse_pid_record(&text)),
        Err(_) => Ok(None),
    }
}

/// `kill(pid, 0)` core (`launcherProcess.js:65`): true when the process
/// exists. Unix: `kill -0` exit status, "Operation not permitted" (EPERM)
/// also means alive, with a `ps` fallback if `kill` is missing. Windows:
/// `tasklist` output contains the pid.
fn pid_alive_core(pid: i64) -> bool {
    #[cfg(windows)]
    {
        let out = std::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
            .output();
        match out {
            Ok(o) => String::from_utf8_lossy(&o.stdout).contains(&pid.to_string()),
            Err(_) => false,
        }
    }
    #[cfg(not(windows))]
    {
        let out = std::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .output();
        match out {
            Ok(o) => {
                o.status.success()
                    || String::from_utf8_lossy(&o.stderr).contains("Operation not permitted")
            }
            Err(_) => std::process::Command::new("ps")
                .args(["-p", &pid.to_string(), "-o", "comm="])
                .output()
                .is_ok_and(|o| o.status.success()),
        }
    }
}

/// Port of `isPidAlive` (`src/cli/utils/launcherProcess.js:65`): invalid pid
/// (per `toPid`) → false; otherwise probe via [`pid_alive_core`].
pub fn is_pid_alive(
    pid: serde_json::Value,
    _arg1: Option<serde_json::Value>,
) -> Result<serde_json::Value, String> {
    let Some(p) = to_pid(Some(&pid)) else {
        return Ok(Value::Bool(false));
    };
    Ok(Value::Bool(pid_alive_core(p)))
}

/// `String(name || "").trim().toLowerCase().replace(/\.exe$/, "")`
/// (`launcherProcess.js:76`): `||` falsy → "", one trailing `.exe` stripped
/// after lowercasing (so `.EXE` strips too).
pub fn normalize_exe_name(name: &Value) -> String {
    let s = if js_truthy(name) {
        js_values::js::js_to_string(name)
    } else {
        String::new()
    };
    let t = js_values::js::js_trim(&s).to_lowercase();
    t.strip_suffix(".exe").map(str::to_string).unwrap_or(t)
}

/// `path.basename` on a `/proc/.../exe` readlink or `ps` comm line
/// (`launcherProcess.js:100`): POSIX separators; trailing `/` ignored,
/// `""`/`"/"` → `""`/`"/"` per Node posix rules (simplified: last segment).
fn js_basename(p: &str) -> String {
    let trimmed = p.trim_end_matches('/');
    match trimmed.rfind('/') {
        Some(i) => trimmed[i + 1..].to_string(),
        None => trimmed.to_string(),
    }
}

/// Pure core of `processMatchesExe` (`launcherProcess.js:100-107`):
/// expected `normalizeExeName(exe)` empty or `!toPid(pid)` → false; compare
/// `normalizeExeName(basename(lookupExeName(pid))) === expected`, lookup
/// failure → false. The lookup (`tasklist`/`ps` execFileSync, `/proc` readlink)
/// is done in `process_matches_exe` via `lookup_exe_name`, injected as the `looked_up` string (Err = lookup threw).
pub fn process_matches_exe_pure(pid: &Value, exe: &Value, looked_up: Result<&str, ()>) -> bool {
    let expected = normalize_exe_name(exe);
    if expected.is_empty() || to_pid(Some(pid)).is_none() {
        return false;
    }
    match looked_up {
        Ok(out) => normalize_exe_name(&Value::String(js_basename(out))) == expected,
        Err(()) => false,
    }
}

/// `lookupExeName` core (`launcherProcess.js:79`): the exe name for `pid`.
/// Windows parses `tasklist` CSV; elsewhere `/proc/PID/exe` (Linux) falls
/// back to `ps -p PID -o comm=`. `Err(())` when the lookup fails.
fn lookup_exe_name(pid: i64) -> Result<String, ()> {
    #[cfg(windows)]
    {
        let out = std::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
            .output()
            .map_err(|_| ())?;
        if !out.status.success() {
            return Err(());
        }
        let text = String::from_utf8_lossy(&out.stdout);
        for line in text.lines() {
            let mut fields = line.split(',').map(str::trim);
            let Some(name) = fields.next() else { continue };
            let Some(id) = fields.next() else { continue };
            let name = name.trim_matches('"');
            if id.trim_matches('"').parse::<i64>() == Ok(pid) {
                return Ok(name.to_string());
            }
        }
        Ok(String::new())
    }
    #[cfg(not(windows))]
    {
        if let Ok(target) = std::fs::read_link(format!("/proc/{pid}/exe")) {
            let s = target.to_string_lossy().into_owned();
            if !s.is_empty() {
                return Ok(s);
            }
        }
        let out = std::process::Command::new("ps")
            .args(["-p", &pid.to_string(), "-o", "comm="])
            .output()
            .map_err(|_| ())?;
        if !out.status.success() {
            return Err(());
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    }
}

/// `processMatchesExe` (`launcherProcess.js:102`): look the exe name up via
/// [`lookup_exe_name`] and reuse [`process_matches_exe_pure`]; lookup failure
/// → false.
pub fn process_matches_exe(
    pid: serde_json::Value,
    exe: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let looked_up: Result<String, ()> = match to_pid(Some(&pid)) {
        Some(p) => lookup_exe_name(p),
        None => Err(()),
    };
    let result = process_matches_exe_pure(
        &pid,
        &exe,
        match &looked_up {
            Ok(s) => Ok(s.as_str()),
            Err(()) => Err(()),
        },
    );
    Ok(Value::Bool(result))
}

/// Pure core of `stopRecordedInstance` (`launcherProcess.js:126-140`):
/// `[serverPid, cliPid]` keeping `toPid(pid) && pid !== selfPid`, each still
/// gated by injected `is_alive`/`matches_exe`; kill errors swallowed per
/// candidate (`killed` collects only successes). Process signalling is done in `stop_recorded_instance`.
pub fn stop_recorded_instance_pure<F, G, K>(
    record: Option<&Value>,
    self_pid: i64,
    mut is_alive: F,
    mut matches_exe: G,
    mut kill_pid: K,
) -> Vec<i64>
where
    F: FnMut(i64) -> bool,
    G: FnMut(i64) -> bool,
    K: FnMut(i64) -> Result<(), String>,
{
    let Some(record) = record else {
        return Vec::new();
    };
    let mut killed = Vec::new();
    for key in ["serverPid", "cliPid"] {
        let Some(pid) = to_pid(record.get(key)) else {
            continue;
        };
        if pid == self_pid {
            continue;
        }
        if !is_alive(pid) || !matches_exe(pid) {
            continue;
        }
        if kill_pid(pid).is_ok() {
            killed.push(pid);
        }
    }
    killed
}

/// `defaultKillPid` core (`launcherProcess.js:112`): unix `kill -9 PID`
/// (SIGKILL), windows `taskkill /F /T /PID PID`. `Err` on non-success.
fn kill_pid_core(pid: i64) -> Result<(), String> {
    #[cfg(windows)]
    let out = std::process::Command::new("taskkill")
        .args(["/F", "/T", "/PID", &pid.to_string()])
        .output();
    #[cfg(not(windows))]
    let out = std::process::Command::new("kill")
        .args(["-9", &pid.to_string()])
        .output();
    match out {
        Ok(o) if o.status.success() => Ok(()),
        Ok(o) => Err(format!(
            "kill of pid {pid} failed: {}",
            String::from_utf8_lossy(&o.stderr).trim()
        )),
        Err(e) => Err(format!("kill of pid {pid} failed: {e}")),
    }
}

/// Port of `stopRecordedInstance` (`src/cli/utils/launcherProcess.js:128`):
/// wire the default probes ([`pid_alive_core`], [`process_matches_exe`],
/// [`kill_pid_core`]) into [`stop_recorded_instance_pure`] using the record's
/// `exe`; returns the array of killed pids.
pub fn stop_recorded_instance(
    record: serde_json::Value,
    _arg1: Option<serde_json::Value>,
) -> Result<serde_json::Value, String> {
    let exe = record.get("exe").cloned().unwrap_or(Value::Null);
    let killed = stop_recorded_instance_pure(
        Some(&record),
        i64::from(std::process::id()),
        pid_alive_core,
        |pid| {
            process_matches_exe(Value::from(pid), exe.clone())
                .ok()
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
        },
        kill_pid_core,
    );
    Ok(Value::Array(killed.into_iter().map(Value::from).collect()))
}

/// Parse a JS number as a port: valid only when finite, integral, and in
/// `0..=65535`. Anything else is an `Err` (plain message).
fn parse_port(port: &Value) -> Result<u16, String> {
    let n = match port {
        Value::Number(n) => n.as_f64(),
        _ => None,
    };
    match n {
        Some(f) if f.fract() == 0.0 && (0.0..=65535.0).contains(&f) && f.is_finite() => {
            Ok(f as u16)
        }
        _ => Err(format!("invalid port: {}", js_to_string(port))),
    }
}

/// Parse an optional timeout (ms) from a numeric value; `None` → default.
fn parse_timeout_ms(v: Option<&Value>, default: u64) -> u64 {
    let parsed = match v {
        Some(Value::Number(n)) => n
            .as_f64()
            .filter(|f| f.is_finite() && *f >= 0.0)
            .map(|f| f as u64),
        _ => None,
    };
    parsed.unwrap_or(default)
}

/// Port of `isPortInUse` (`src/cli/utils/launcherProcess.js:147`): TCP-connect
/// probe (default host `127.0.0.1`, default timeout 500ms). `Ok(true)` when
/// the connect succeeds, `Ok(false)` on refusal/timeout.
pub fn is_port_in_use(
    port: serde_json::Value,
    host: Option<String>,
    timeout_ms: Option<serde_json::Value>,
) -> Result<serde_json::Value, String> {
    use std::net::{TcpStream, ToSocketAddrs as _};
    use std::time::Duration;
    let p = parse_port(&port)?;
    let h = host.unwrap_or_else(|| "127.0.0.1".to_string());
    let timeout = Duration::from_millis(parse_timeout_ms(timeout_ms.as_ref(), 500));
    let addr = (h.as_str(), p)
        .to_socket_addrs()
        .map_err(|e| format!("invalid host: {h}: {e}"))?
        .next()
        .ok_or_else(|| format!("could not resolve host: {h}"))?;
    Ok(Value::Bool(
        TcpStream::connect_timeout(&addr, timeout).is_ok(),
    ))
}

/// `pollUntil` core (`launcherProcess.js:160`) over (timeoutMs, intervalMs),
/// defaults 3000/50: check immediately, then sleep interval until the deadline.
fn poll_until<F: FnMut() -> bool>(mut check: F, timeout_ms: u64, interval_ms: u64) -> bool {
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(timeout_ms);
    loop {
        if check() {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(interval_ms));
    }
}

/// Read `timeoutMs`/`intervalMs` (defaults 3000/50) from an opts object.
fn poll_opts(opts: Option<&Value>) -> (u64, u64) {
    let get = |key: &str| opts.and_then(|o| o.get(key));
    (
        parse_timeout_ms(get("timeoutMs"), 3000),
        parse_timeout_ms(get("intervalMs"), 50),
    )
}

/// Port of `waitForPortFree` (`src/cli/utils/launcherProcess.js:169`):
/// `true` once the port is no longer in use, `false` at the deadline.
pub fn wait_for_port_free(
    port: serde_json::Value,
    opts: Option<serde_json::Value>,
) -> Result<serde_json::Value, String> {
    let (timeout_ms, interval_ms) = poll_opts(opts.as_ref());
    let free = poll_until(
        || {
            is_port_in_use(port.clone(), None, None)
                .ok()
                .and_then(|v| v.as_bool())
                .map(|in_use| !in_use)
                .unwrap_or(false)
        },
        timeout_ms,
        interval_ms,
    );
    Ok(Value::Bool(free))
}

/// Port of `waitForPidsExit` (`src/cli/utils/launcherProcess.js:173`):
/// `true` once every pid (non-number entries ignored, as `toPid`) is dead.
pub fn wait_for_pids_exit(
    pids: serde_json::Value,
    arg1: Option<serde_json::Value>,
) -> Result<serde_json::Value, String> {
    let (timeout_ms, interval_ms) = poll_opts(arg1.as_ref());
    let pid_list: Vec<i64> = match &pids {
        Value::Array(a) => a.iter().filter_map(|v| to_pid(Some(v))).collect(),
        _ => Vec::new(),
    };
    let gone = poll_until(
        || pid_list.iter().all(|&p| !pid_alive_core(p)),
        timeout_ms,
        interval_ms,
    );
    Ok(Value::Bool(gone))
}

/// `getAvailableModelsGrouped` — two HTTP calls; use
/// `group_available_models` on their injected results.
pub fn get_available_models_grouped() -> Result<serde_json::Value, String> {
    Err("getAvailableModelsGrouped calls the api client — not done in this crate".to_string())
}

/// `PROVIDER_ID_TO_ALIAS` / `PROVIDER_ALIAS_ORDER` / `PROVIDER_ALIAS_NAMES`
/// (`modelSelector.js:8-62`).
pub const PROVIDER_ID_TO_ALIAS: &[(&str, &str)] = &[
    ("claude", "cc"),
    ("codex", "cx"),
    ("gemini-cli", "gc"),
    ("github", "gh"),
    ("antigravity", "ag"),
    ("iflow", "if"),
    ("qwen", "qw"),
    ("kiro", "kr"),
    ("cursor", "cu"),
    ("cline", "cline"),
    ("clinepass", "clinepass"),
    ("qoder", "qd"),
    ("qoder-cn", "qd"),
    ("gitlab", "gitlab"),
    ("codebuddy-cn", "cb"),
    ("codebuddy-intl", "cbai"),
    ("kimchi", "kimchi"),
    ("grok-cli", "grok-cli"),
    ("trae", "trae"),
    ("windsurf", "windsurf"),
    ("zed", "zed"),
    ("opencode", "oc"),
    ("opencode-go", "ocg"),
    ("opencode-zen", "ocz"),
];
pub const PROVIDER_ALIAS_ORDER: &[&str] = &[
    "cc",
    "ag",
    "cx",
    "if",
    "qw",
    "gc",
    "gh",
    "kr",
    "oc",
    "openrouter",
    "glm",
    "kimi",
    "minimax",
    "openai",
    "anthropic",
    "gemini",
];
pub const PROVIDER_ALIAS_NAMES: &[(&str, &str)] = &[
    ("cc", "Claude Code"),
    ("ag", "Antigravity"),
    ("cx", "OpenAI Codex"),
    ("if", "iFlow AI"),
    ("qw", "Qwen Code"),
    ("gc", "Gemini CLI"),
    ("gh", "GitHub Copilot"),
    ("kr", "Kiro AI"),
    ("oc", "OpenCode Free"),
    ("opencode", "OpenCode Free"),
    ("openrouter", "OpenRouter"),
    ("glm", "Zai GLM Coding"),
    ("kimi", "Kimi Coding"),
    ("minimax", "Minimax Coding"),
    ("openai", "OpenAI"),
    ("anthropic", "Anthropic"),
    ("gemini", "Gemini"),
];

/// Pure core of `getAvailableModelsGrouped` (`modelSelector.js:66-112`):
/// `!modelsResult.success` (truthiness) → `{combos: [], groups: {}}`;
/// connections `success ? data?.connections || [] : []`; skip
/// `isActive === false` (strict) / falsy `provider`; alias via
/// `providerSpecificData?.prefix || PROVIDER_ID_TO_ALIAS[p] || p`;
/// no-auth set seeded `{opencode, oc}`; `owned_by === "combo"` (strict)
/// → combos else grouped when `activeAliases` has the provider
/// (absent `owned_by` → never matches). HTTP fetches stay JS.
pub fn group_available_models(models_result: &Value, providers_result: &Value) -> Value {
    let empty = || serde_json::json!({"combos": [], "groups": {}});
    if !js_values::js::prop(models_result, "success").is_some_and(js_truthy) {
        return empty();
    }
    let success = js_values::js::prop(providers_result, "success").is_some_and(js_truthy);
    let connections: Vec<Value> = if success {
        match js_values::js::prop(providers_result, "data")
            .and_then(|d| js_values::js::prop(d, "connections"))
        {
            Some(c) if js_truthy(c) => match c {
                Value::Array(a) => a.clone(),
                _ => Vec::new(),
            },
            _ => Vec::new(),
        }
    } else {
        Vec::new()
    };
    let mut active: Vec<String> = vec!["opencode".into(), "oc".into()];
    for conn in &connections {
        if matches!(
            js_values::js::prop(conn, "isActive"),
            Some(Value::Bool(false))
        ) {
            continue;
        }
        let Some(pv) = js_values::js::prop(conn, "provider") else {
            continue;
        };
        if !js_truthy(pv) {
            continue;
        }
        let p = js_values::js::js_to_string(pv);
        if !active.contains(&p) {
            active.push(p.clone());
        }
        let prefix = js_values::js::prop(conn, "providerSpecificData")
            .and_then(|d| js_values::js::prop(d, "prefix"));
        let alias = match prefix.filter(|v| js_truthy(v)) {
            Some(v) => js_values::js::js_to_string(v),
            None => PROVIDER_ID_TO_ALIAS
                .iter()
                .find(|(k, _)| *k == p)
                .map(|(_, v)| v.to_string())
                .unwrap_or_else(|| p.clone()),
        };
        if !active.contains(&alias) {
            active.push(alias);
        }
    }
    let models: Vec<Value> = match js_values::js::prop(models_result, "data")
        .and_then(|d| js_values::js::prop(d, "data"))
    {
        Some(Value::Array(a)) => a.clone(),
        _ => Vec::new(),
    };
    let mut combos: Vec<Value> = Vec::new();
    let mut groups = serde_json::Map::new();
    for m in &models {
        let owned = js_values::js::prop(m, "owned_by");
        if js_values::js::strict_eq_str(owned, "combo") {
            combos.push(js_values::js::prop(m, "id").cloned().unwrap_or(Value::Null));
            continue;
        }
        let Some(ov) = owned.filter(|v| !js_values::js::is_undefined(v)) else {
            continue;
        };
        let provider = js_values::js::js_to_string(ov);
        if !active.contains(&provider) {
            continue;
        }
        groups
            .entry(provider)
            .or_insert_with(|| Value::Array(Vec::new()))
            .as_array_mut()
            .expect("groups entry is array")
            .push(js_values::js::prop(m, "id").cloned().unwrap_or(Value::Null));
    }
    serde_json::json!({"combos": combos, "groups": groups})
}

/// `Object.keys(groups).sort` by alias order (`modelSelector.js:164-167`):
/// unknown alias rank 999; ties keep insertion order (V8 sort is stable).
pub fn sort_provider_keys(keys: &mut [String]) {
    let rank = |a: &String| {
        PROVIDER_ALIAS_ORDER
            .iter()
            .position(|x| x == a)
            .map(|i| i as i64)
            .unwrap_or(999)
    };
    keys.sort_by_key(|a| rank(a));
}

/// `parseInt(input, 10)` → NaN or the parsed integer (leading whitespace,
/// sign, then digits; trailing junk ignored). Shared by the input.js and
/// modelSelector.js selection loops.
pub fn js_parse_int_10(s: &str) -> f64 {
    let t = js_values::js::js_trim(s);
    let (sign, digits) = if let Some(r) = t.strip_prefix('-') {
        (-1.0, r)
    } else if let Some(r) = t.strip_prefix('+') {
        (1.0, r)
    } else {
        (1.0, t)
    };
    let num: String = digits.chars().take_while(|c| c.is_ascii_digit()).collect();
    if num.is_empty() {
        return f64::NAN;
    }
    sign * num.parse::<f64>().unwrap_or(f64::NAN)
}

/// `select` answer check (`input.js:59-67`): return 0-based index when
/// `parseInt` lands in `1..=len`, else None (re-prompt). Loop is done in `select`/`confirm`.
pub fn parse_select_answer(answer: &str, len: usize) -> Option<usize> {
    let num = js_parse_int_10(answer);
    if !num.is_nan() && num >= 1.0 && num <= len as f64 {
        Some((num as usize) - 1)
    } else {
        None
    }
}

/// `confirm` answer check (`input.js:70-78`): `answer.toLowerCase()` —
/// note the answer already went through `prompt`'s trim; returns None to
/// re-ask. Loop is done in `select`/`confirm`.
pub fn parse_confirm_answer(answer: &str) -> Option<bool> {
    match answer.to_lowercase().as_str() {
        "y" | "yes" => Some(true),
        "n" | "no" => Some(false),
        _ => None,
    }
}

/// `(answer || "").trim()` inside `prompt` (`input.js:49-57`): readline
/// answer strings are already strings, but the `||` guards null/undefined.
pub fn prompt_answer(answer: Option<&Value>) -> String {
    match answer.filter(|v| js_truthy(v)) {
        Some(v) => js_values::js::js_trim(&js_values::js::js_to_string(v)).to_string(),
        None => String::new(),
    }
}

/// `selectModelFromList` option destructure (`modelSelector.js:114-116`):
/// `{ excludeCombos = false } = options` — destructuring default applies
/// only when the property is `undefined`, so `excludeCombos: 0` stays 0
/// (falsy) while `null` stays null. The loop + `prompt` calls stay JS;
/// `excludeCombos ? [] : rawCombos` is the caller's truthiness check.
pub fn exclude_combos_flag(options: Option<&Value>) -> Option<&Value> {
    let v = options.and_then(|o| js_values::js::prop(o, "excludeCombos"));
    match v {
        None => None,
        Some(x) if js_values::js::is_undefined(x) => None,
        Some(x) => Some(x),
    }
}

/// `selectModelFromList` — api fetch + interactive prompt loop;
pub fn select_model_from_list(
    _title: String,
    _current_value: Option<String>,
    _options: Option<serde_json::Value>,
    _stdout: &mut String,
) -> Result<Option<String>, String> {
    Err("selectModelFromList calls the api client + prompts — not done in this crate".to_string())
}

// ---------- typed wrappers (from the former `cli-utils` crate's lib.rs) ----------

/// `comboModelId(model)` — typed form of [`combo_model_id_value`].
pub fn combo_model_id(model: &Value) -> Result<Value, String> {
    combo_model_id_value(model.clone())
}

/// `showBox(title, content, width?)` -> printed text.
pub fn show_box(title: String, content: String, width: Option<f64>) -> Result<String, String> {
    let mut out = String::new();
    show_box_port(title, content, width, &mut out)?;
    Ok(out)
}

/// `showMenu(title, items, footer?)` -> printed text.
pub fn show_menu(
    title: String,
    items: Vec<String>,
    footer: Option<String>,
) -> Result<String, String> {
    let mut out = String::new();
    show_menu_port(title, items, footer, &mut out)?;
    Ok(out)
}

/// `showTable(headers, rows)` -> printed text.
pub fn show_table(headers: Vec<String>, rows: &Value) -> Result<String, String> {
    let mut out = String::new();
    show_table_port(headers, rows.clone(), &mut out)?;
    Ok(out)
}

/// `showStatus(message, type?)` -> printed text.
pub fn show_status(message: String, r#type: Option<String>) -> Result<String, String> {
    let mut out = String::new();
    show_status_port(message, r#type, &mut out)?;
    Ok(out)
}

/// `showHeader(title, subtitle)` -> printed text.
pub fn show_header(title: String, subtitle: String) -> Result<String, String> {
    let mut out = String::new();
    show_header_port(title, subtitle, &mut out)?;
    Ok(out)
}

/// `truncate(text, maxLength)`.
pub fn truncate_typed(text: String, max_length: f64) -> Result<String, String> {
    truncate(text, max_length)
}

/// `formatDate(date)`.
pub fn format_date_typed(date: &Value) -> Result<String, String> {
    format_date(date.clone())
}

/// `formatNumber(num)`.
pub fn format_number_typed(num: f64) -> Result<String, String> {
    format_number(num)
}

/// `formatBytes(bytes)`.
pub fn format_bytes_typed(bytes: f64) -> Result<String, String> {
    format_bytes(bytes)
}

/// `getRelativeTime(date)`.
pub fn get_relative_time_typed(date: &Value) -> Result<String, String> {
    get_relative_time(date.clone())
}

/// `getPidFilePath(dataDir)`.
pub fn get_pid_file_path_typed(data_dir: &Value) -> Result<Value, String> {
    get_pid_file_path(data_dir.clone())
}

#[cfg(test)]
mod unknown_triage_tests {
    use super::*;

    #[test]
    fn format_date_legacy_forms_match_v8() {
        // Golden forms probed against Node/V8 Date.parse (TZ=UTC; the
        // port renders local components as UTC per module docs).
        for (input, want) in [
            ("1/2", "2001-01-02 00:00:00"),
            ("12/25", "2001-12-25 00:00:00"),
            ("2/30", "2001-03-02 00:00:00"),
            ("dec-25", "2001-12-25 00:00:00"),
            ("25 Dec", "2001-12-25 00:00:00"),
            ("Jan 2024", "2024-01-01 00:00:00"),
            ("15-Jan-2024", "2024-01-15 00:00:00"),
            ("n-32", "2032-01-01 00:00:00"),
            ("a,32", "2032-01-01 00:00:00"),
            ("123", "123-01-01 00:00:00"), // year renders unpadded
            ("0", "2000-01-01 00:00:00"),
            ("key_name-1", "2001-01-01 00:00:00"),
            ("2024 01 15", "2024-01-15 00:00:00"),
            ("01 15 2024", "2024-01-15 00:00:00"),
            ("1-2-3", "2003-01-02 00:00:00"),
            ("99-01-01", "1999-01-01 00:00:00"),
            ("key_name-13", "Invalid Date"),
            ("31-12-2024", "Invalid Date"),
            ("01-2024", "Invalid Date"),
            ("1/32", "Invalid Date"),
        ] {
            assert_eq!(
                format_date(Value::String(input.to_string())).unwrap(),
                want,
                "input {input}"
            );
        }
    }

    #[test]
    fn win32_join_normalize_matches_node() {
        // `path.win32.join(dir, "launcher.pid")` probed against Node.
        for (dir, want) in [
            (r"C:\foo", r"C:\foo\launcher.pid"),
            ("C:foo", r"C:foo\launcher.pid"),
            ("C:", r"C:\launcher.pid"),
            (r"\\server\share", r"\\server\share\launcher.pid"),
            (r"\\server\share\dir", r"\\server\share\dir\launcher.pid"),
            (r"\\server", r"\\server\launcher.pid\"),
            (r"\\server\share\..\x", r"\\server\share\x\launcher.pid"),
            (r"\\?\C:\foo", r"\\?\C:\foo\launcher.pid"),
            (r"\\.\C:\foo", r"\\.\C:\foo\launcher.pid"),
            (r"\foo", r"\foo\launcher.pid"),
            (r"\..\foo", r"\foo\launcher.pid"),
            ("/foo", r"\foo\launcher.pid"),
            ("//server/share", r"\\server\share\launcher.pid"),
            (r"foo\bar\..\baz", r"foo\baz\launcher.pid"),
            (r"..\foo", r"..\foo\launcher.pid"),
            (r"C:..\foo", r"C:..\foo\launcher.pid"),
            (r"1:\foo", r".\1:\foo\launcher.pid"),
            ("c:/foo/bar", r"c:\foo\bar\launcher.pid"),
        ] {
            assert_eq!(
                normalize_win_path(&format!("{dir}\\launcher.pid")),
                want,
                "dir {dir}"
            );
        }
    }
}
