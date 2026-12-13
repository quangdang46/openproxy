#![forbid(unsafe_code)]

use serde_json::Value;
use std::sync::OnceLock;

// ---------------------------------------------------------------------------
// SHA3/Keccak-f[1600] tables — same construction as deepseek-pow-hash.js:5-31
// ---------------------------------------------------------------------------

struct Sha3Tables {
    pi: [usize; 24],
    rotl: [u32; 24],
    iota_h: [u32; 24],
    iota_l: [u32; 24],
}

fn sha3_tables() -> &'static Sha3Tables {
    static TABLES: OnceLock<Sha3Tables> = OnceLock::new();
    TABLES.get_or_init(|| {
        let mut pi = [0usize; 24];
        let mut rotl = [0u32; 24];
        let mut iota_h = [0u32; 24];
        let mut iota_l = [0u32; 24];
        // JS: let R = 1n; ... R = ((R << 1n) ^ ((R >> 7n) * 0x71n)) % 256n
        // R stays < 256 * 0x71 < 2^15, so u64 is exact.
        let mut r: u64 = 1;
        let (mut x, mut y) = (1usize, 0usize);
        for round in 0..24usize {
            let nx = y;
            let ny = (2 * x + 3 * y) % 5;
            x = nx;
            y = ny;
            pi[round] = 2 * (5 * y + x);
            rotl[round] = (((round + 1) * (round + 2)) / 2 % 64) as u32;
            // t ^= 1n << ((1n << BigInt(j)) - 1n) for j in 0..7 → bits 0,1,3,7,15,31,63,127
            let mut t: u128 = 0;
            for j in 0..7u32 {
                r = ((r << 1) ^ ((r >> 7) * 0x71)) % 256;
                if r & 2 != 0 {
                    t ^= 1u128 << ((1u128 << j) - 1);
                }
            }
            iota_h[round] = (t & 0xFFFF_FFFF) as u32;
            iota_l[round] = ((t >> 32) & 0xFFFF_FFFF) as u32;
        }
        Sha3Tables {
            pi,
            rotl,
            iota_h,
            iota_l,
        }
    })
}

// ---------------------------------------------------------------------------
// keccak-f permutation — transliteration of keccakP in deepseek-pow-hash.js:56-89.
// `s` is 50 u32 words = 25 lanes of (H, L); JS treats the pair as a 64-bit value.
// ---------------------------------------------------------------------------

#[inline]
fn rotl_pair(h: u32, l: u32, s: u32) -> (u32, u32) {
    // 64-bit rotate-left of (h << 32 | l) by s (s in 1..=63).
    let v = ((h as u64) << 32) | l as u64;
    let r = v.rotate_left(s);
    ((r >> 32) as u32, r as u32)
}

fn keccak_p(s: &mut [u32; 50], rounds: usize) {
    let t = sha3_tables();
    let mut b = [0u32; 10];
    for round in (24 - rounds)..24 {
        // theta
        for x in 0..10 {
            b[x] = s[x] ^ s[x + 10] ^ s[x + 20] ^ s[x + 30] ^ s[x + 40];
        }
        let mut x = 0;
        while x < 10 {
            let idx1 = (x + 8) % 10;
            let idx0 = (x + 2) % 10;
            let (th, tl) = rotl_pair(b[idx0], b[idx0 + 1], 1);
            let th = th ^ b[idx1];
            let tl = tl ^ b[idx1 + 1];
            let mut y = 0;
            while y < 50 {
                s[x + y] ^= th;
                s[x + y + 1] ^= tl;
                y += 10;
            }
            x += 2;
        }
        // rho + pi
        let (mut cur_h, mut cur_l) = (s[2], s[3]);
        for i in 0..24 {
            let shift = t.rotl[i];
            let (th, tl) = rotl_pair(cur_h, cur_l, shift);
            let pi = t.pi[i];
            cur_h = s[pi];
            cur_l = s[pi + 1];
            s[pi] = th;
            s[pi + 1] = tl;
        }
        // chi
        let mut y = 0;
        while y < 50 {
            let b0 = s[y];
            let b1 = s[y + 1];
            let b2 = s[y + 2];
            let b3 = s[y + 3];
            s[y] ^= !s[y + 2] & s[y + 4];
            s[y + 1] ^= !s[y + 3] & s[y + 5];
            s[y + 2] ^= !s[y + 4] & s[y + 6];
            s[y + 3] ^= !s[y + 5] & s[y + 7];
            s[y + 4] ^= !s[y + 6] & s[y + 8];
            s[y + 5] ^= !s[y + 7] & s[y + 9];
            s[y + 6] ^= !s[y + 8] & b0;
            s[y + 7] ^= !s[y + 9] & b1;
            s[y + 8] ^= !b0 & b2;
            s[y + 9] ^= !b1 & b3;
            y += 10;
        }
        // iota
        s[0] ^= t.iota_h[round];
        s[1] ^= t.iota_l[round];
    }
}

const ROUNDS: usize = 23;
const BLOCK: usize = 136;

// Byte access into the u32 state, little-endian like the JS typed-array views.
#[inline]
fn byte_get(s: &[u32; 50], pos: usize) -> u8 {
    (s[pos / 4] >> (8 * (pos % 4))) as u8
}

#[inline]
fn byte_xor(s: &mut [u32; 50], pos: usize, v: u8) {
    s[pos / 4] ^= (v as u32) << (8 * (pos % 4));
}

// ---------------------------------------------------------------------------
// JS value coercion helpers
// ---------------------------------------------------------------------------

fn is_marker(v: &Value, key: &str) -> bool {
    v.as_object()
        .is_some_and(|o| o.len() == 1 && o.contains_key(key))
}

/// JS `ToString` for JSON-representable values → UTF-16 code units.
/// Objects without custom toString give "[object Object]"; arrays join with ","
/// (null/undefined elements become empty strings).
fn js_to_string_units(v: &Value) -> Result<Vec<u16>, String> {
    match v {
        Value::String(s) => Ok(s.encode_utf16().collect()),
        Value::Bool(b) => Ok(if *b {
            b"true".to_vec()
        } else {
            b"false".to_vec()
        }
        .into_iter()
        .map(|c| c as u16)
        .collect()),
        Value::Null => Ok("null".encode_utf16().collect()),
        Value::Number(_) => js_values::js::as_number(v)
            .map(|n| js_values::js::number_to_string(n).encode_utf16().collect())
            .ok_or_else(|| "TypeError: Cannot convert object to primitive value".to_string()),
        Value::Array(items) => {
            let mut out = Vec::new();
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',' as u16);
                }
                if item.is_null() || is_marker(item, "$undefined") {
                    continue; // join renders null/undefined as ""
                }
                out.extend(js_to_string_units(item)?);
            }
            Ok(out)
        }
        Value::Object(_) => {
            if is_marker(v, "$undefined") {
                return Ok("undefined".encode_utf16().collect());
            }
            if is_marker(v, "$utf16")
                && let Some(u) = js_values::js::string_units(v)
            {
                return Ok(u);
            }
            if is_marker(v, "$num")
                && let Some(n) = js_values::js::as_number(v)
            {
                return Ok(js_values::js::number_to_string(n).encode_utf16().collect());
            }
            Ok("[object Object]".encode_utf16().collect())
        }
    }
}

/// JS whitespace (WhiteSpace + LineTerminator production) as UTF-16 units.
fn is_js_ws(u: u16) -> bool {
    matches!(
        u,
        0x0009 | 0x000A | 0x000B | 0x000C | 0x000D | 0x0020 | 0x00A0 | 0x1680 | 0x2000
            ..=0x200A | 0x2028 | 0x2029 | 0x202F | 0x205F | 0x3000 | 0xFEFF
    )
}

fn trim_units(units: &[u16]) -> &[u16] {
    let mut start = 0;
    let mut end = units.len();
    while start < end && is_js_ws(units[start]) {
        start += 1;
    }
    while end > start && is_js_ws(units[end - 1]) {
        end -= 1;
    }
    &units[start..end]
}

fn units_eq_ascii(units: &[u16], s: &str) -> bool {
    units.len() == s.len() && units.iter().zip(s.encode_utf16()).all(|(a, b)| *a == b)
}

/// JS `Number(string)` for the numeric-string grammar (StrNumericLiteral).
fn js_str_to_number(units_in: &[u16]) -> f64 {
    let u = trim_units(units_in);
    if u.is_empty() {
        return 0.0;
    }
    // Infinity (case-sensitive, optional sign)
    let (neg_inf, pos) = if u.first() == Some(&(b'-' as u16)) {
        (true, &u[1..])
    } else if u.first() == Some(&(b'+' as u16)) {
        (false, &u[1..])
    } else {
        (false, u)
    };
    if units_eq_ascii(pos, "Infinity") {
        return if neg_inf {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        };
    }
    // Radix literals (0x/0b/0o) carry no sign: "-0x10" and "+0x10" are NaN.
    let unsigned = u.first() != Some(&(b'-' as u16)) && u.first() != Some(&(b'+' as u16));
    if unsigned && u.len() >= 2 && u[0] == '0' as u16 {
        match u[1] {
            c if c == 'x' as u16 || c == 'X' as u16 => {
                return parse_radix_digits(&u[2..], 16).unwrap_or(f64::NAN);
            }
            c if c == 'b' as u16 || c == 'B' as u16 => {
                return parse_radix_digits(&u[2..], 2).unwrap_or(f64::NAN);
            }
            c if c == 'o' as u16 || c == 'O' as u16 => {
                return parse_radix_digits(&u[2..], 8).unwrap_or(f64::NAN);
            }
            _ => {}
        }
    }
    parse_decimal(u).unwrap_or(f64::NAN)
}

fn digit_val(u: u16, radix: u32) -> Option<u32> {
    let d = match u {
        c if (c as u8 as char).is_ascii_digit() => (c as u8 - b'0') as u32,
        c if (c as u8 as char).is_ascii_lowercase() => (c as u8 - b'a' + 10) as u32,
        c if (c as u8 as char).is_ascii_uppercase() => (c as u8 - b'A' + 10) as u32,
        _ => return None,
    };
    if d < radix { Some(d) } else { None }
}

/// `0x…`/`0b…`/`0o…` digits must be non-empty and all valid.
fn parse_radix_digits(units: &[u16], radix: u32) -> Option<f64> {
    if units.is_empty() {
        return None;
    }
    let mut v = 0.0f64;
    for &u in units {
        v = v * radix as f64 + digit_val(u, radix)? as f64;
    }
    Some(v)
}

/// Decimal StrDecimalLiteral: [+-]? ( digits [.digits*]? | .digits+ ) ([eE][+-]?digits+)?
fn parse_decimal(units: &[u16]) -> Option<f64> {
    let mut i = 0;
    let neg = if i < units.len() && units[i] == b'-' as u16 {
        i += 1;
        true
    } else if i < units.len() && units[i] == b'+' as u16 {
        i += 1;
        false
    } else {
        false
    };
    let int_start = i;
    while i < units.len() && digit_val(units[i], 10).is_some() {
        i += 1;
    }
    let int_end = i;
    let mut frac_start = int_end;
    let mut frac_end = int_end;
    if i < units.len() && units[i] == b'.' as u16 {
        i += 1;
        frac_start = i;
        while i < units.len() && digit_val(units[i], 10).is_some() {
            i += 1;
        }
        frac_end = i;
    }
    let int_digits = int_end - int_start;
    let frac_digits = frac_end - frac_start;
    if int_digits == 0 && frac_digits == 0 {
        return None;
    }
    let mut exp: i64 = 0;
    if i < units.len() && (units[i] == 'e' as u16 || units[i] == 'E' as u16) {
        i += 1;
        let mut exp_neg = false;
        if i < units.len() && (units[i] == b'-' as u16 || units[i] == b'+' as u16) {
            exp_neg = units[i] == b'-' as u16;
            i += 1;
        }
        let es = i;
        while i < units.len() && digit_val(units[i], 10).is_some() {
            i += 1;
        }
        if i == es {
            return None; // exponent marker with no digits → not a number
        }
        let mut e = 0i64;
        for &u in &units[es..i] {
            e = (e
                .saturating_mul(10)
                .saturating_add(digit_val(u, 10).unwrap() as i64))
            .min(1_000_000);
        }
        exp = if exp_neg { -e } else { e };
    }
    if i != units.len() {
        return None;
    }
    // value = (int_digits ++ frac_digits) * 10^(exp - frac_digits); feed Rust's
    // correctly-rounded parser a normalized "<sign><digits>e<exp>" literal.
    let mut lit = String::new();
    if neg {
        lit.push('-');
    }
    for &u in &units[int_start..int_end] {
        lit.push((u as u8) as char);
    }
    for &u in &units[frac_start..frac_end] {
        lit.push((u as u8) as char);
    }
    lit.push('e');
    lit.push_str(&(exp - frac_digits as i64).to_string());
    lit.parse::<f64>().ok()
}

/// JS `Number(v)` (ToNumber) for JSON-representable values.
fn js_to_number(v: &Value) -> f64 {
    match v {
        Value::Number(_) => js_values::js::as_number(v).unwrap_or(f64::NAN),
        Value::String(_) => js_values::js::string_units(v)
            .map(|u| js_str_to_number(&u))
            .unwrap_or(f64::NAN),
        Value::Bool(b) => {
            if *b {
                1.0
            } else {
                0.0
            }
        }
        Value::Null => 0.0,
        Value::Array(_) => {
            // Number(array) = Number(ToString(array))
            let s = js_to_string_units(v).unwrap_or_default();
            js_str_to_number(&s)
        }
        Value::Object(_) => {
            if is_marker(v, "$undefined") {
                return f64::NAN;
            }
            if is_marker(v, "$num") {
                return js_values::js::as_number(v).unwrap_or(f64::NAN);
            }
            if is_marker(v, "$utf16") {
                return js_values::js::string_units(v)
                    .map(|u| js_str_to_number(&u))
                    .unwrap_or(f64::NAN);
            }
            f64::NAN // "[object Object]" → NaN
        }
    }
}

/// JS `Number.isSafeInteger(v)` — no coercion.
fn js_is_safe_integer(v: &Value) -> bool {
    match js_values::js::as_number(v) {
        Some(n) => n.is_finite() && n.fract() == 0.0 && n.abs() <= 9_007_199_254_740_991.0,
        None => false,
    }
}

/// `parseInt(str, 16)` on already-sliced units: trim ws, sign, optional 0x, hex digits.
fn parse_int_hex(units_in: &[u16]) -> f64 {
    let u = trim_units(units_in);
    if u.is_empty() {
        return f64::NAN;
    }
    let (neg, rest) = if u[0] == b'-' as u16 {
        (true, &u[1..])
    } else if u[0] == b'+' as u16 {
        (false, &u[1..])
    } else {
        (false, u)
    };
    // radix 16 allows a 0x prefix after the sign
    let digits = if rest.len() >= 2
        && rest[0] == '0' as u16
        && (rest[1] == 'x' as u16 || rest[1] == 'X' as u16)
    {
        &rest[2..]
    } else {
        rest
    };
    let mut v = 0.0f64;
    let mut any = false;
    for &c in digits {
        match digit_val(c, 16) {
            Some(d) => {
                v = v * 16.0 + d as f64;
                any = true;
            }
            None => break,
        }
    }
    if !any {
        return f64::NAN;
    }
    if neg { -v } else { v }
}

/// ToUint8 of a number (typed-array store semantics).
fn to_u8(n: f64) -> u8 {
    if n.is_nan() {
        return 0;
    }
    // ToIntegerOrInfinity then modulo 2^32, then & 0xFF — rem_euclid(256) agrees
    // for all finite values within f64 integer precision.
    let t = n.trunc();
    if !t.is_finite() {
        return 0; // Infinity truncates to itself; ToUint8(±Infinity) = +0
    }
    (t as i64).rem_euclid(256) as u8
}

// ---------------------------------------------------------------------------
// findDeepSeekPowNonce — open-sse/lib/deepseek-pow-hash.js:92
// ---------------------------------------------------------------------------

/// `challenge.slice(i*2, i*2+2)` → the string parseInt sees, or the JS TypeError.
fn challenge_slice(challenge: &Value, start: usize, end: usize) -> Result<Vec<u16>, String> {
    match challenge {
        Value::String(_) => {
            let units = js_values::js::string_units(challenge).unwrap_or_default();
            let s = start.min(units.len());
            let e = end.min(units.len()).max(s);
            Ok(units[s..e].to_vec())
        }
        Value::Array(items) => {
            // Array.prototype.slice → sub-array; parseInt then does ToString = join(",")
            let s = start.min(items.len());
            let e = end.min(items.len()).max(s);
            let sub = Value::Array(items[s..e].to_vec());
            js_to_string_units(&sub)
        }
        Value::Null => Err("TypeError: Cannot read properties of null (reading 'slice')".into()),
        _ if is_marker(challenge, "$undefined") => {
            Err("TypeError: Cannot read properties of undefined (reading 'slice')".into())
        }
        _ => Err("TypeError: challenge.slice is not a function".into()),
    }
}

fn pow_core(prefix_units: &[u16], target: &[u8; 32], difficulty: f64) -> i64 {
    // TextEncoder.encode(prefix): UTF-8 with lone surrogates → U+FFFD.
    let prefix_bytes: Vec<u8> = prefix_units
        .iter()
        .flat_map(|&u| {
            char::decode_utf16(std::iter::once(u))
                .map(|r| r.unwrap_or(char::REPLACEMENT_CHARACTER))
                .collect::<String>()
                .into_bytes()
        })
        .collect();

    // absorb prefix into a zeroed 200-byte (50 u32) state, rate 136
    let mut state = [0u32; 50];
    let mut pos = 0usize;
    for &byte in &prefix_bytes {
        byte_xor(&mut state, pos, byte);
        pos += 1;
        if pos == BLOCK {
            keccak_p(&mut state, ROUNDS);
            pos = 0;
        }
    }
    let snap_state = state;
    let snap_pos = pos;

    let mut nonce: i64 = 0;
    while (nonce as f64) < difficulty {
        let mut st = snap_state;
        let mut p = snap_pos;
        // String(nonce): JS number → shortest repr; integer < 2^53 prints plain.
        let str_repr = if (0..9_007_199_254_740_992i64).contains(&nonce) {
            nonce.to_string()
        } else {
            js_values::js::number_to_string(nonce as f64)
        };
        for ch in str_repr.bytes() {
            byte_xor(&mut st, p, ch);
            p += 1;
            if p == BLOCK {
                keccak_p(&mut st, ROUNDS);
                p = 0;
            }
        }
        // finish: pad10*1 with 0x06 domain, 0x80 final bit
        byte_xor(&mut st, p, 0x06);
        byte_xor(&mut st, BLOCK - 1, 0x80);
        keccak_p(&mut st, ROUNDS);
        let ok = target
            .iter()
            .enumerate()
            .all(|(i, &t)| byte_get(&st, i) == t);
        if ok {
            return nonce;
        }
        nonce += 1;
    }
    -1
}

/// Port of `findDeepSeekPowNonce` (`open-sse/lib/deepseek-pow-hash.js:92`).
pub fn find_deep_seek_pow_nonce(
    prefix: Value,
    challenge: Value,
    difficulty: Value,
) -> Result<Value, String> {
    // target: 32 bytes from challenge.slice(i*2, i*2+2) → parseInt(...,16) → ToUint8
    let mut target = [0u8; 32];
    for (i, slot) in target.iter_mut().enumerate() {
        let units = challenge_slice(&challenge, i * 2, i * 2 + 2)?;
        *slot = to_u8(parse_int_hex(&units));
    }

    let prefix_units = js_to_string_units(&prefix)?;
    let difficulty_n = js_to_number(&difficulty);
    let nonce = pow_core(&prefix_units, &target, difficulty_n);
    Ok(js_values::js::number(nonce as f64))
}

// ---------------------------------------------------------------------------
// solveDeepSeekPow — open-sse/lib/deepseek-pow.js:150 (+ validateChallenge :21)
// ---------------------------------------------------------------------------

const MAX_DIFFICULTY: i64 = 250_000;
const MAX_SALT_LENGTH: usize = 1024;
const ALGORITHM: &str = "DeepSeekHashV1";

/// Port of `solveDeepSeekPow` (`open-sse/lib/deepseek-pow.js:150`).
pub fn solve_deep_seek_pow(
    algorithm: Value,
    challenge: Value,
    salt: Value,
    difficulty: Value,
    expire_at: Value,
) -> Result<Value, String> {
    // validateChallenge — checks run in source order, first failure throws.
    // 1. algorithm !== "DeepSeekHashV1"  (strict !==; no coercion)
    let alg_is = matches!(&algorithm, Value::String(s) if s == ALGORITHM);
    if !alg_is {
        let shown = js_to_string_units(&algorithm)
            .map(|u| String::from_utf16_lossy(&u))
            .unwrap_or_else(|_| "[object Object]".into());
        return Err(format!("Unsupported DeepSeek PoW algorithm: {shown}"));
    }
    // 2. /^[a-f0-9]{64}$/i.test(challenge) — test() does ToString first.
    let challenge_str_units = js_to_string_units(&challenge)?;
    let hex_ok = challenge_str_units.len() == 64
        && challenge_str_units
            .iter()
            .all(|&u| digit_val(u, 16).is_some());
    if !hex_ok {
        return Err("DeepSeek PoW challenge must be a 64-character SHA3-256 hex digest".into());
    }
    // validated.challenge = challenge.toLowerCase() — challenge must be a real
    // string here (an Array can pass the regex via join(",") but has no
    // toLowerCase → V8 TypeError).
    let challenge_lower_units: Vec<u16> = match &challenge {
        Value::String(_) | Value::Object(_)
            if js_values::js::string_units(&challenge).is_some() =>
        {
            challenge_str_units
                .iter()
                .map(|&u| {
                    if (b'a' as u16..=b'z' as u16).contains(&u) {
                        u
                    } else if (b'A' as u16..=b'Z' as u16).contains(&u) {
                        u + 32
                    } else {
                        u
                    }
                })
                .collect()
        }
        _ => return Err("TypeError: challenge.toLowerCase is not a function".into()),
    };
    // 3. salt: typeof string, 1..=1024 UTF-16 units
    let salt_units = match &salt {
        Value::String(_) => js_values::js::string_units(&salt).unwrap_or_default(),
        _ => {
            return Err(format!(
                "DeepSeek PoW salt must contain 1-{MAX_SALT_LENGTH} characters"
            ));
        }
    };
    if salt_units.is_empty() || salt_units.len() > MAX_SALT_LENGTH {
        return Err(format!(
            "DeepSeek PoW salt must contain 1-{MAX_SALT_LENGTH} characters"
        ));
    }
    // 4. difficulty: Number.isSafeInteger, 1..=250000
    let diff_n = match js_values::js::as_number(&difficulty) {
        Some(n) if js_is_safe_integer(&difficulty) => n,
        _ => {
            return Err(format!(
                "DeepSeek PoW difficulty must be an integer from 1 to {MAX_DIFFICULTY}"
            ));
        }
    };
    if !(1.0..=MAX_DIFFICULTY as f64).contains(&diff_n) {
        return Err(format!(
            "DeepSeek PoW difficulty must be an integer from 1 to {MAX_DIFFICULTY}"
        ));
    }
    // 5. expireAt: Number.isSafeInteger, >= 0
    if !js_is_safe_integer(&expire_at)
        || js_values::js::as_number(&expire_at)
            .map(|n| n < 0.0)
            .unwrap_or(true)
    {
        return Err("DeepSeek PoW expiry must be a non-negative safe integer".into());
    }
    let expire_n = js_values::js::as_number(&expire_at).unwrap_or(0.0);

    // validated = { challenge: lower, prefix: `${salt}_${expireAt}_`, difficulty }
    let mut prefix_units = salt_units.clone();
    prefix_units.push('_' as u16);
    prefix_units.extend(js_values::js::number_to_string(expire_n).encode_utf16());
    prefix_units.push('_' as u16);

    // target bytes from the (lowercased) challenge hex
    let mut target = [0u8; 32];
    for (i, slot) in target.iter_mut().enumerate() {
        *slot = to_u8(parse_int_hex(&challenge_lower_units[i * 2..i * 2 + 2]));
    }
    let nonce = pow_core(&prefix_units, &target, diff_n);
    Ok(js_values::js::number(nonce as f64))
}
