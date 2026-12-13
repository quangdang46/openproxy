#![forbid(unsafe_code)]

use js_values::js::{
    as_number, is_undefined, number, number_to_string, string_units, undefined as js_undefined,
    utf16_string,
};
use serde_json::{Map, Value};

// ---- shared JS-value helpers (marker-aware, pure Rust via js-bridge) ---------

fn is_undef(v: &Value) -> bool {
    is_undefined(v)
}

fn marker<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    let o = v.as_object()?;
    (o.len() == 1).then(|| o.get(key)).flatten()
}

/// JS `typeof` for the marker-carrying wire values.
fn js_typeof(v: &Value) -> &'static str {
    match v {
        Value::Null => "object",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "object",
        Value::Object(_) => {
            if string_units(v).is_some() {
                "string"
            } else if as_number(v).is_some() {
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

fn is_record(v: &Value) -> bool {
    js_typeof(v) == "object" && !v.is_null() && !matches!(v, Value::Array(_))
}

/// Own-property lookup by UTF-16 units (handles `$utf16obj` keys).
fn member_get<'a>(v: &'a Value, key_units: &[u16]) -> Option<&'a Value> {
    if let Some(entries) = marker(v, "$utf16obj").and_then(|e| e.as_array()) {
        for pair in entries {
            if let Some(arr) = pair.as_array()
                && arr.len() == 2
                && let Some(u) = string_units(&arr[0])
                && u == key_units
            {
                return Some(&arr[1]);
            }
        }
        return None;
    }
    let o = v.as_object()?;
    o.iter()
        .find(|(k, _)| k.encode_utf16().eq(key_units.iter().copied()))
        .map(|(_, val)| val)
}

/// `String(v)` for error interpolation (JSON-domain subset).
fn js_str_lossy(v: &Value) -> String {
    match js_typeof(v) {
        "string" => string_units(v)
            .map(|u| String::from_utf16_lossy(&u))
            .unwrap_or_default(),
        "number" => as_number(v).map(number_to_string).unwrap_or_default(),
        "bigint" => marker(v, "$bigint")
            .and_then(|b| b.as_str())
            .unwrap_or_default()
            .to_string(),
        "boolean" => match v {
            Value::Bool(b) => b.to_string(),
            _ => String::new(),
        },
        "undefined" => "undefined".into(),
        _ => {
            if v.is_null() {
                "null".into()
            } else if let Value::Array(a) = v {
                a.iter().map(js_str_lossy).collect::<Vec<_>>().join(",")
            } else {
                "[object Object]".into()
            }
        }
    }
}

fn units_str(units: &[u16]) -> String {
    String::from_utf16_lossy(units)
}

fn ascii_units(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

fn u16s(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

fn units_eq_str(units: &[u16], s: &str) -> bool {
    units == s.encode_utf16().collect::<Vec<_>>().as_slice()
}

fn value_str_eq(v: &Value, s: &str) -> bool {
    js_typeof(v) == "string" && string_units(v).is_some_and(|u| units_eq_str(&u, s))
}

// ---- JS JSON.parse -------------------------------------------------------------
//
// A compact `JSON.parse` engine operating on UTF-16 units, ported verbatim
// from the scaffold `port.rs`: strings with lone surrogates become `$utf16`
// markers, objects with non-UTF-16 keys become `$utf16obj`, and non-finite
// numbers become `$num`. This is domain behavior (JS `JSON.parse`
// semantics), not transport scaffolding.

struct JsonParser<'a> {
    units: &'a [u16],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn ws(&mut self) {
        while self.pos < self.units.len()
            && matches!(self.units[self.pos], 0x20 | 0x09 | 0x0A | 0x0D)
        {
            self.pos += 1;
        }
    }
    fn peek(&self) -> Option<u16> {
        self.units.get(self.pos).copied()
    }
    fn expect(&mut self, u: u16) -> Result<(), ()> {
        if self.peek() == Some(u) {
            self.pos += 1;
            Ok(())
        } else {
            Err(())
        }
    }
    fn literal(&mut self, word: &[u16]) -> Result<(), ()> {
        if self.units.len() - self.pos >= word.len()
            && &self.units[self.pos..self.pos + word.len()] == word
        {
            self.pos += word.len();
            Ok(())
        } else {
            Err(())
        }
    }
    fn parse_value(&mut self, depth: usize) -> Result<Value, ()> {
        self.ws();
        let c = self.peek().ok_or(())?;
        // `depth` counts enclosing containers; reject a new container
        // past the shared MAX_JSON_DEPTH instead of recursing toward
        // a stack-overflow abort on hostile upstream text.
        if depth >= openproxy_core::json_depth::MAX_JSON_DEPTH
            && (c == b'{' as u16 || c == b'[' as u16)
        {
            return Err(());
        }
        if c == b'{' as u16 {
            self.parse_object(depth)
        } else if c == b'[' as u16 {
            self.parse_array(depth)
        } else if c == b'"' as u16 {
            self.parse_string().map(value_from_units)
        } else if c == b't' as u16 {
            self.literal(&u16s("true"))?;
            Ok(Value::Bool(true))
        } else if c == b'f' as u16 {
            self.literal(&u16s("false"))?;
            Ok(Value::Bool(false))
        } else if c == b'n' as u16 {
            self.literal(&u16s("null"))?;
            Ok(Value::Null)
        } else {
            self.parse_number()
        }
    }
    fn parse_object(&mut self, depth: usize) -> Result<Value, ()> {
        self.expect(b'{' as u16)?;
        self.ws();
        // (key_units, value) pairs; dedup by units, last value wins at first position.
        let mut pairs: Vec<(Vec<u16>, Value)> = Vec::new();
        let mut index: std::collections::HashMap<Vec<u16>, usize> =
            std::collections::HashMap::new();
        if self.peek() == Some(b'}' as u16) {
            self.pos += 1;
        } else {
            loop {
                self.ws();
                let key = self.parse_string_units()?;
                self.ws();
                self.expect(b':' as u16)?;
                let val = self.parse_value(depth + 1)?;
                if let Some(&i) = index.get(&key) {
                    pairs[i].1 = val;
                } else {
                    index.insert(key.clone(), pairs.len());
                    pairs.push((key, val));
                }
                self.ws();
                let c = self.peek().ok_or(())?;
                if c == b',' as u16 {
                    self.pos += 1;
                } else if c == b'}' as u16 {
                    self.pos += 1;
                    break;
                } else {
                    return Err(());
                }
            }
        }
        // Emit plain object when every key is well-formed; else $utf16obj.
        let mut all_ok = true;
        for (k, _) in &pairs {
            if String::from_utf16(k).is_err() {
                all_ok = false;
                break;
            }
        }
        if all_ok {
            let mut o = Map::new();
            for (k, v) in pairs {
                o.insert(String::from_utf16(&k).unwrap(), v);
            }
            Ok(Value::Object(o))
        } else {
            let entries: Vec<Value> = pairs
                .into_iter()
                .map(|(k, v)| Value::Array(vec![value_from_units(k), v]))
                .collect();
            let mut o = Map::new();
            o.insert("$utf16obj".into(), Value::Array(entries));
            Ok(Value::Object(o))
        }
    }
    fn parse_array(&mut self, depth: usize) -> Result<Value, ()> {
        self.expect(b'[' as u16)?;
        self.ws();
        let mut items = Vec::new();
        if self.peek() == Some(b']' as u16) {
            self.pos += 1;
            return Ok(Value::Array(items));
        }
        loop {
            items.push(self.parse_value(depth + 1)?);
            self.ws();
            let c = self.peek().ok_or(())?;
            if c == b',' as u16 {
                self.pos += 1;
            } else if c == b']' as u16 {
                self.pos += 1;
                break;
            } else {
                return Err(());
            }
        }
        Ok(Value::Array(items))
    }
    fn hex4(&mut self) -> Result<u16, ()> {
        let mut v: u32 = 0;
        for _ in 0..4 {
            let c = self.peek().ok_or(())?;
            let d = if (b'0' as u16..=b'9' as u16).contains(&c) {
                c - b'0' as u16
            } else if (b'a' as u16..=b'f' as u16).contains(&c) {
                c - b'a' as u16 + 10
            } else if (b'A' as u16..=b'F' as u16).contains(&c) {
                c - b'A' as u16 + 10
            } else {
                return Err(());
            };
            v = v * 16 + d as u32;
            self.pos += 1;
        }
        Ok(v as u16)
    }
    fn parse_string_units(&mut self) -> Result<Vec<u16>, ()> {
        self.expect(b'"' as u16)?;
        let mut out = Vec::new();
        loop {
            let c = self.peek().ok_or(())?;
            self.pos += 1;
            if c == b'"' as u16 {
                return Ok(out);
            } else if c == b'\\' as u16 {
                let e = self.peek().ok_or(())?;
                self.pos += 1;
                if e == b'"' as u16 {
                    out.push(0x22);
                } else if e == b'\\' as u16 {
                    out.push(0x5C);
                } else if e == b'/' as u16 {
                    out.push(0x2F);
                } else if e == b'b' as u16 {
                    out.push(0x08);
                } else if e == b'f' as u16 {
                    out.push(0x0C);
                } else if e == b'n' as u16 {
                    out.push(0x0A);
                } else if e == b'r' as u16 {
                    out.push(0x0D);
                } else if e == b't' as u16 {
                    out.push(0x09);
                } else if e == b'u' as u16 {
                    out.push(self.hex4()?);
                } else {
                    return Err(());
                }
            } else if (0x00..=0x1F).contains(&c) {
                return Err(());
            } else {
                out.push(c);
            }
        }
    }
    fn parse_string(&mut self) -> Result<Vec<u16>, ()> {
        self.parse_string_units()
    }
    fn parse_number(&mut self) -> Result<Value, ()> {
        let start = self.pos;
        if self.peek() == Some(b'-' as u16) {
            self.pos += 1;
        }
        let c = self.peek().ok_or(())?;
        if c == b'0' as u16 {
            self.pos += 1;
        } else if (b'1' as u16..=b'9' as u16).contains(&c) {
            while matches!(self.peek(), Some(d) if (b'0' as u16..=b'9' as u16).contains(&d)) {
                self.pos += 1;
            }
        } else {
            return Err(());
        }
        if self.peek() == Some(b'.' as u16) {
            self.pos += 1;
            let ds = self.pos;
            while matches!(self.peek(), Some(c) if (b'0' as u16..=b'9' as u16).contains(&c)) {
                self.pos += 1;
            }
            if self.pos == ds {
                return Err(());
            }
        }
        if self.peek() == Some(b'e' as u16) || self.peek() == Some(b'E' as u16) {
            self.pos += 1;
            if self.peek() == Some(b'+' as u16) || self.peek() == Some(b'-' as u16) {
                self.pos += 1;
            }
            let ds = self.pos;
            while matches!(self.peek(), Some(c) if (b'0' as u16..=b'9' as u16).contains(&c)) {
                self.pos += 1;
            }
            if self.pos == ds {
                return Err(());
            }
        }
        let text: String = self.units[start..self.pos]
            .iter()
            .map(|&u| char::from_u32(u as u32).unwrap_or('\u{FFFD}'))
            .collect();
        let n: f64 = text.parse().map_err(|_| ())?;
        Ok(number(n))
    }
}

/// `JSON.parse(str)` → Value, or `Err(())` on SyntaxError.
fn js_json_parse(units: &[u16]) -> Result<Value, ()> {
    let mut p = JsonParser { units, pos: 0 };
    let v = p.parse_value(0)?;
    p.ws();
    if p.pos != units.len() {
        return Err(());
    }
    Ok(v)
}

fn value_from_units(units: Vec<u16>) -> Value {
    match String::from_utf16(&units) {
        Ok(s) => Value::String(s),
        Err(_) => {
            let mut o = Map::new();
            o.insert(
                "$utf16".into(),
                Value::Array(units.into_iter().map(Value::from).collect()),
            );
            Value::Object(o)
        }
    }
}

// ---- delta decoder --------------------------------------------------------------

const UNSAFE_SEGMENTS: [&str; 3] = ["__proto__", "constructor", "prototype"];

fn is_unsafe_units(u: &[u16]) -> bool {
    UNSAFE_SEGMENTS
        .iter()
        .any(|s| u == s.encode_utf16().collect::<Vec<_>>().as_slice())
}

/// `assertSafeValue` — recursive unsafe-key scan.
fn assert_safe_value(v: &Value) -> Result<(), String> {
    match v {
        Value::Array(a) => {
            for item in a {
                assert_safe_value(item)?;
            }
            Ok(())
        }
        Value::Object(o) => {
            if marker(v, "$utf16obj").is_some() {
                // $utf16obj keys are lone-surrogate strings — never the ASCII
                // unsafe names; recurse into values only.
                if let Some(entries) = o.get("$utf16obj").and_then(|e| e.as_array()) {
                    for pair in entries {
                        if let Some(arr) = pair.as_array() {
                            for item in arr.iter().skip(1) {
                                assert_safe_value(item)?;
                            }
                        }
                    }
                }
                return Ok(());
            }
            for (k, item) in o {
                if UNSAFE_SEGMENTS.contains(&k.as_str()) {
                    return Err(format!("Unsafe object key in ChatGPT Web delta: {}", k));
                }
                assert_safe_value(item)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// `appendValue(current, incoming)` — current is a real value (null/undefined
/// clone the incoming).
fn append_value(current: &Value, incoming: &Value) -> Result<Value, String> {
    assert_safe_value(incoming)?;
    if current.is_null() || is_undef(current) {
        return Ok(incoming.clone());
    }
    if js_typeof(current) == "string" && js_typeof(incoming) == "string" {
        let mut u = string_units(current).unwrap_or_default();
        u.extend(string_units(incoming).unwrap_or_default());
        return Ok(utf16_string(&u));
    }
    if let Value::Array(cur) = current {
        let mut result = cur.clone();
        if let Value::Array(inc) = incoming {
            for item in inc {
                result.push(item.clone());
            }
        } else {
            result.push(incoming.clone());
        }
        return Ok(Value::Array(result));
    }
    if is_record(current) && is_record(incoming) {
        let mut merged = match current {
            Value::Object(o) => o.clone(),
            _ => Map::new(),
        };
        if let Value::Object(io) = incoming {
            for (k, v) in io {
                merged.insert(k.clone(), v.clone());
            }
        }
        return Ok(Value::Object(merged));
    }
    Err(format!(
        "Cannot append ChatGPT Web delta values ({}, {})",
        js_typeof(current),
        js_typeof(incoming)
    ))
}

/// `pointerSegments(pointer)` — pointer as UTF-16 units.
fn pointer_segments(pointer: &[u16]) -> Result<Vec<Vec<u16>>, String> {
    if pointer.is_empty() {
        return Ok(Vec::new());
    }
    if pointer[0] != '/' as u16 {
        return Err(format!(
            "Invalid ChatGPT Web JSON Pointer: {}",
            units_str(pointer)
        ));
    }
    let mut segments = Vec::new();
    let mut cur: Vec<u16> = Vec::new();
    for &u in &pointer[1..] {
        if u == '/' as u16 {
            segments.push(std::mem::take(&mut cur));
        } else {
            cur.push(u);
        }
    }
    segments.push(cur);
    for seg in &mut segments {
        // ~1 → / then ~0 → ~ (RFC 6901 order).
        let mut out = Vec::with_capacity(seg.len());
        let mut i = 0;
        while i < seg.len() {
            if seg[i] == '~' as u16 && i + 1 < seg.len() && seg[i + 1] == '1' as u16 {
                out.push('/' as u16);
                i += 2;
            } else if seg[i] == '~' as u16 && i + 1 < seg.len() && seg[i + 1] == '0' as u16 {
                out.push('~' as u16);
                i += 2;
            } else {
                out.push(seg[i]);
                i += 1;
            }
        }
        *seg = out;
        if is_unsafe_units(seg) {
            return Err(format!("Unsafe JSON Pointer segment: {}", units_str(seg)));
        }
    }
    Ok(segments)
}

/// `arrayIndex(segment, length, allowEnd)` — segment as UTF-16 units.
fn array_index(segment: &[u16], length: usize, allow_end: bool) -> Result<usize, String> {
    if allow_end && segment == [b'-' as u16] {
        return Ok(length);
    }
    let valid = !segment.is_empty()
        && segment
            .iter()
            .all(|&u| (b'0' as u16..=b'9' as u16).contains(&u))
        && (segment.len() == 1 || segment[0] != '0' as u16);
    if !valid {
        return Err(format!(
            "Invalid ChatGPT Web array index: {}",
            units_str(segment)
        ));
    }
    let mut n: u128 = 0;
    for &u in segment {
        n = n * 10 + (u - '0' as u16) as u128;
        if n > 9_007_199_254_740_991 {
            break;
        }
    }
    // Number.isSafeInteger bound.
    if n > 9_007_199_254_740_991 {
        return Err(format!(
            "ChatGPT Web array index is out of bounds: {}",
            units_str(segment)
        ));
    }
    let len_i = length as i128;
    let upper = if allow_end { len_i } else { len_i - 1 };
    if n as i128 > upper {
        return Err(format!(
            "ChatGPT Web array index is out of bounds: {}",
            units_str(segment)
        ));
    }
    Ok(n as usize)
}

/// `requireOperation(value)` → op string units.
fn require_operation(value: &Value) -> Result<Vec<u16>, String> {
    if js_typeof(value) != "string" {
        return Err(format!(
            "Unsupported delta operation: {}",
            js_str_lossy(value)
        ));
    }
    let units = string_units(value).unwrap_or_default();
    const OPS: [&str; 4] = ["add", "append", "patch", "replace"];
    if !OPS.iter().any(|op| units_eq_str(&units, op)) {
        return Err(format!(
            "Unsupported delta operation: {}",
            units_str(&units)
        ));
    }
    Ok(units)
}

fn op_is(op: &[u16], name: &str) -> bool {
    units_eq_str(op, name)
}

/// Mutable descent + leaf apply, mirroring applyAt/applyAtRoot/applyToArray/
/// applyToObject. `document` is the decoder's document slot.
fn apply_at(
    document: &mut Value,
    path: &[u16],
    operation: &[u16],
    value: &Value,
) -> Result<(), String> {
    assert_safe_value(value)?;
    let segments = pointer_segments(path)?;
    if segments.is_empty() {
        // applyAtRoot
        if op_is(operation, "add") || op_is(operation, "replace") {
            *document = value.clone();
            return Ok(());
        }
        if op_is(operation, "append") {
            let new_doc = append_value(document, value)?;
            *document = new_doc;
            return Ok(());
        }
        // patch
        let entries = match value {
            Value::Array(a) => a,
            _ => {
                return Err("ChatGPT Web patch value must be an array".into());
            }
        };
        for entry in entries {
            if !is_record(entry) {
                return Err(
                    "ChatGPT Web patch entry requires an explicit path and operation".into(),
                );
            }
            let p = member_get(entry, &ascii_units("p"));
            let p_units = match p {
                Some(v) if js_typeof(v) == "string" => string_units(v).unwrap_or_default(),
                _ => {
                    return Err(
                        "ChatGPT Web patch entry requires an explicit path and operation".into(),
                    );
                }
            };
            let o = member_get(entry, &ascii_units("o"));
            let op = require_operation(o.unwrap_or(&Value::Null))?;
            let v = member_get(entry, &ascii_units("v"))
                .cloned()
                .unwrap_or_else(js_undefined);
            apply_at(document, &p_units, &op, &v)?;
        }
        return Ok(());
    }

    descend(document, &segments, path, operation, value)
}

#[allow(clippy::too_many_arguments)]
fn descend(
    node: &mut Value,
    segs: &[Vec<u16>],
    path: &[u16],
    operation: &[u16],
    value: &Value,
) -> Result<(), String> {
    if segs.len() == 1 {
        let key = &segs[0];
        return match node {
            Value::Array(arr) => apply_to_array(arr, key, operation, value),
            v if is_record(v) => {
                let obj = v.as_object_mut().unwrap();
                apply_to_object(obj, key, operation, value)
            }
            _ => Err(format!(
                "ChatGPT Web delta path is not mutable: {}",
                units_str(path)
            )),
        };
    }
    let seg = &segs[0];
    match node {
        Value::Array(arr) => {
            // JS `parent[arrayIndex(seg, len, false)]` — arrayIndex errors
            // (invalid index / out of bounds) propagate unchanged.
            let idx = array_index(seg, arr.len(), false)?;
            descend(&mut arr[idx], &segs[1..], path, operation, value)
        }
        v if is_record(v) => {
            let obj = v.as_object_mut().unwrap();
            let found = obj
                .iter()
                .find(|(k, _)| k.encode_utf16().eq(seg.iter().copied()))
                .map(|(k, _)| k.clone());
            match found {
                Some(k) => descend(&mut obj[&k], &segs[1..], path, operation, value),
                None => Err(format!(
                    "ChatGPT Web delta path does not exist: {}",
                    units_str(path)
                )),
            }
        }
        _ => Err(format!(
            "ChatGPT Web delta path does not exist: {}",
            units_str(path)
        )),
    }
}

fn apply_to_array(
    target: &mut Vec<Value>,
    key: &[u16],
    operation: &[u16],
    value: &Value,
) -> Result<(), String> {
    if op_is(operation, "patch") {
        return Err("Nested ChatGPT Web patch is unsupported".into());
    }
    if op_is(operation, "add") {
        let idx = array_index(key, target.len(), true)?;
        target.insert(idx, value.clone());
        return Ok(());
    }
    let idx = array_index(key, target.len(), false)?;
    let new_val = if op_is(operation, "append") {
        append_value(&target[idx], value)?
    } else {
        value.clone()
    };
    target[idx] = new_val;
    Ok(())
}

fn apply_to_object(
    target: &mut Map<String, Value>,
    key: &[u16],
    operation: &[u16],
    value: &Value,
) -> Result<(), String> {
    if op_is(operation, "patch") {
        return Err("Nested ChatGPT Web patch is unsupported".into());
    }
    let existing = target
        .iter()
        .find(|(k, _)| k.encode_utf16().eq(key.iter().copied()))
        .map(|(k, _)| k.clone());
    if !op_is(operation, "add") && existing.is_none() {
        return Err(format!(
            "ChatGPT Web delta target does not exist: {}",
            units_str(key)
        ));
    }
    if op_is(operation, "append") {
        // hasOwn guaranteed for non-add; append on existing key.
        let k = existing.unwrap_or_default();
        let cur = target.get(&k).cloned().unwrap_or_else(js_undefined);
        let nv = append_value(&cur, value)?;
        target.insert(k, nv);
    } else {
        // add/replace → cloneValue; key may be new (lossy for lone surrogates).
        let k = existing.unwrap_or_else(|| units_str(key));
        target.insert(k, value.clone());
    }
    Ok(())
}

/// `applyDelta(value)` on decoder state fields.
fn apply_delta(
    document: &mut Value,
    last_path: &mut Value,
    last_operation: &mut Value,
    value: &Value,
) -> Result<(), String> {
    if !is_record(value) {
        return Err("ChatGPT Web delta payload must be an object".into());
    }
    let p_member = member_get(value, &ascii_units("p"));
    let path_val = match p_member {
        Some(v) => v.clone(),
        None => last_path.clone(),
    };
    let o_member = member_get(value, &ascii_units("o"));
    let op_val = match o_member {
        Some(v) => {
            let units = require_operation(v)?;
            utf16_string(&units)
        }
        None => last_operation.clone(),
    };
    if js_typeof(&path_val) != "string" || op_val.is_null() {
        return Err("ChatGPT Web delta requires a current or inherited path and operation".into());
    }
    let path_units = string_units(&path_val).unwrap_or_default();
    let op_units = string_units(&op_val).unwrap_or_default();
    *last_path = path_val;
    *last_operation = op_val;
    let v = member_get(value, &ascii_units("v"))
        .cloned()
        .unwrap_or_else(js_undefined);
    apply_at(document, &path_units, &op_units, &v)
}

// ---- SSE event parser ------------------------------------------------------------

/// One parsed SSE event from `parseChatGptWebEncodedItem`.
///
/// `json` is `Some` only when the joined `data:` payload is exactly
/// `[DONE]`-free valid JSON per the embedded JS `JSON.parse` engine —
/// matching the original's swallow-on-parse-failure behavior.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct SseEvent {
    /// The `event:` field (default `"message"`). Lossy UTF-16 → UTF-8.
    pub event: String,
    /// The joined `data:` lines. Lossy UTF-16 → UTF-8.
    pub data: String,
    /// Parsed `data:` payload, when present and valid JSON.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub json: Option<Value>,
    /// `data:` was exactly `[DONE]`.
    pub done: bool,
}

/// `parseChatGptWebEncodedItem(encodedItem)` — parse one SSE chunk into
/// events. In JS this threw `TypeError` for non-string input; the typed
/// API takes `&str`, so the function is infallible (see crate docs).
pub fn parse_chatgpt_web_encoded_item(encoded_item: &str) -> Vec<SseEvent> {
    // replace(/\r\n?/g, "\n")
    let raw: Vec<u16> = encoded_item.encode_utf16().collect();
    let mut norm: Vec<u16> = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == '\r' as u16 {
            norm.push('\n' as u16);
            i += if i + 1 < raw.len() && raw[i + 1] == '\n' as u16 {
                2
            } else {
                1
            };
        } else {
            norm.push(raw[i]);
            i += 1;
        }
    }
    // split("\n")
    let mut lines: Vec<Vec<u16>> = vec![Vec::new()];
    for &u in &norm {
        if u == '\n' as u16 {
            lines.push(Vec::new());
        } else {
            lines.last_mut().unwrap().push(u);
        }
    }

    let mut events: Vec<SseEvent> = Vec::new();
    let mut event_name: Vec<u16> = ascii_units("message");
    let mut data_lines: Vec<Vec<u16>> = Vec::new();
    let mut has_data = false;

    fn dispatch(
        event_name: &mut Vec<u16>,
        data_lines: &mut Vec<Vec<u16>>,
        has_data: &mut bool,
        events: &mut Vec<SseEvent>,
    ) {
        if !*has_data {
            *event_name = ascii_units("message");
            data_lines.clear();
        } else {
            let mut data: Vec<u16> = Vec::new();
            for (j, dl) in data_lines.iter().enumerate() {
                if j > 0 {
                    data.push('\n' as u16);
                }
                data.extend(dl.iter().copied());
            }
            let done = units_eq_str(&data, "[DONE]");
            let json = if done {
                None
            } else {
                js_json_parse(&data).ok()
            };
            events.push(SseEvent {
                event: String::from_utf16_lossy(event_name),
                data: String::from_utf16_lossy(&data),
                json,
                done,
            });
            *event_name = ascii_units("message");
            data_lines.clear();
            *has_data = false;
        }
    }

    for line in &lines {
        if line.is_empty() {
            dispatch(&mut event_name, &mut data_lines, &mut has_data, &mut events);
            continue;
        }
        if line[0] == ':' as u16 {
            continue;
        }
        let colon = line.iter().position(|&u| u == ':' as u16);
        let (field, mut value): (&[u16], Vec<u16>) = match colon {
            Some(c) => (&line[..c], line[c + 1..].to_vec()),
            None => (line, Vec::new()),
        };
        if value.first() == Some(&(' ' as u16)) {
            value.remove(0);
        }
        if units_eq_str(field, "event") {
            event_name = if value.is_empty() {
                ascii_units("message")
            } else {
                value
            };
        } else if units_eq_str(field, "data") {
            data_lines.push(value);
            has_data = true;
        }
    }
    dispatch(&mut event_name, &mut data_lines, &mut has_data, &mut events);
    events
}

// ---- decoder state ----------------------------------------------------------------

/// The result of a successful [`ChatGptWebDeltaDecoder::ingest`].
///
/// On `Err`, the decoder still holds every mutation applied before the
/// failing delta — identical to the JS original, which returns the
/// partially-mutated state next to the error.
#[derive(Debug)]
pub struct Ingested {
    /// All SSE events parsed from the input chunk.
    pub events: Vec<SseEvent>,
    /// At least one `delta` event applied successfully.
    pub changed: bool,
    /// The stream saw a `done` event (`streamDone` in the JS state).
    pub done: bool,
}

/// Stateful decoder for ChatGPT's compact `delta_encoding: v1` document
/// stream — the typed replacement for the JS `ChatGptWebDeltaV1Decoder`
/// class (which kept its state in a serializable wire object).
///
/// State fields mirror the JS `{document,lastPath,lastOperation,
/// streamDone}` object; `last_path`/`last_operation` stay `Value`s because
/// inherited paths can carry `$utf16` string markers.
#[derive(Debug, Default)]
pub struct ChatGptWebDeltaDecoder {
    document: Value,
    last_path: Value,
    last_operation: Value,
    stream_done: bool,
}

impl ChatGptWebDeltaDecoder {
    /// `decoderInit()` — fresh decoder state.
    pub fn new() -> Self {
        Self::default()
    }

    /// `decoderSnapshot(state)` → deep clone of the current document.
    pub fn snapshot(&self) -> Value {
        self.document.clone()
    }

    /// `decoderIngest(state, encodedItem)` — parse one SSE chunk and apply
    /// its `delta`/`delta_encoding` events to the document.
    ///
    /// Errors leave the decoder's partial mutations in place (the JS
    /// original's `{state, error}` channel). The returned [`Ingested`]
    /// carries the parsed events, whether any delta changed the document,
    /// and the stream-done flag.
    pub fn ingest(&mut self, encoded_item: &str) -> Result<Ingested, String> {
        let events = parse_chatgpt_web_encoded_item(encoded_item);
        let mut changed = false;

        for event in &events {
            if event.event == "delta_encoding" {
                // event.json !== "v1" — absent json → undefined ≠ "v1".
                let is_v1 = event.json.as_ref().is_some_and(|v| value_str_eq(v, "v1"));
                if !is_v1 {
                    let shown = event
                        .json
                        .as_ref()
                        .map(js_str_lossy)
                        .unwrap_or_else(|| "undefined".into());
                    return Err(format!("Unsupported ChatGPT Web delta encoding: {shown}"));
                }
                self.document = Value::Null;
                self.last_path = Value::Null;
                self.last_operation = Value::Null;
                self.stream_done = false;
                continue;
            }
            if event.event == "delta" {
                let json = event.json.clone().unwrap_or_else(js_undefined);
                match apply_delta(
                    &mut self.document,
                    &mut self.last_path,
                    &mut self.last_operation,
                    &json,
                ) {
                    Ok(()) => changed = true,
                    Err(e) => return Err(e),
                }
            }
            if event.done {
                self.stream_done = true;
            }
        }

        Ok(Ingested {
            events,
            changed,
            done: self.stream_done,
        })
    }
}

// ---- ported engine section ----

// ---- shared JS-semantics helpers ----------------------------------------------

fn is_undef_value(v: &Value) -> bool {
    js_values::js::is_undefined(v)
}

fn marker_value<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    let o = v.as_object()?;
    (o.len() == 1).then(|| o.get(key)).flatten()
}

fn js_typeof_value(v: &Value) -> &'static str {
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
            } else if marker_value(v, "$bigint").is_some() {
                "bigint"
            } else if marker_value(v, "$undefined").is_some() {
                "undefined"
            } else {
                "object"
            }
        }
    }
}

fn is_record_value(v: &Value) -> bool {
    js_typeof_value(v) == "object" && !v.is_null() && !matches!(v, Value::Array(_))
}

/// `member_get` — own-property lookup by UTF-16 units (handles `$utf16obj`).
fn member_get_value<'a>(v: &'a Value, key_units: &[u16]) -> Option<&'a Value> {
    if let Some(entries) = marker_value(v, "$utf16obj").and_then(|e| e.as_array()) {
        for pair in entries {
            if let Some(arr) = pair.as_array()
                && arr.len() == 2
                && let Some(u) = js_values::js::string_units(&arr[0])
                && u == key_units
            {
                return Some(&arr[1]);
            }
        }
        return None;
    }
    let o = v.as_object()?;
    o.iter()
        .find(|(k, _)| k.encode_utf16().eq(key_units.iter().copied()))
        .map(|(_, val)| val)
}

/// `String(v)` for error interpolation (JSON-domain subset).
fn js_str_lossy_value(v: &Value) -> String {
    match js_typeof_value(v) {
        "string" => js_values::js::string_units(v)
            .map(|u| String::from_utf16_lossy(&u))
            .unwrap_or_default(),
        "number" => js_values::js::as_number(v)
            .map(js_values::js::number_to_string)
            .unwrap_or_default(),
        "bigint" => marker_value(v, "$bigint")
            .and_then(|b| b.as_str())
            .unwrap_or_default()
            .to_string(),
        "boolean" => match v {
            Value::Bool(b) => b.to_string(),
            _ => String::new(),
        },
        "undefined" => "undefined".into(),
        _ => {
            if v.is_null() {
                "null".into()
            } else if let Value::Array(a) = v {
                a.iter().map(js_str_lossy).collect::<Vec<_>>().join(",")
            } else {
                "[object Object]".into()
            }
        }
    }
}

fn units_str_value(units: &[u16]) -> String {
    String::from_utf16_lossy(units)
}

fn ascii_units_value(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

fn u16s_value(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

// ---- JS JSON.parse -------------------------------------------------------------

struct JsonParserEngine<'a> {
    units: &'a [u16],
    pos: usize,
}

impl<'a> JsonParserEngine<'a> {
    fn ws(&mut self) {
        while self.pos < self.units.len()
            && matches!(self.units[self.pos], 0x20 | 0x09 | 0x0A | 0x0D)
        {
            self.pos += 1;
        }
    }
    fn peek(&self) -> Option<u16> {
        self.units.get(self.pos).copied()
    }
    fn expect(&mut self, u: u16) -> Result<(), ()> {
        if self.peek() == Some(u) {
            self.pos += 1;
            Ok(())
        } else {
            Err(())
        }
    }
    fn literal(&mut self, word: &[u16]) -> Result<(), ()> {
        if self.units.len() - self.pos >= word.len()
            && &self.units[self.pos..self.pos + word.len()] == word
        {
            self.pos += word.len();
            Ok(())
        } else {
            Err(())
        }
    }
    fn parse_value(&mut self, depth: usize) -> Result<Value, ()> {
        self.ws();
        let c = self.peek().ok_or(())?;
        // `depth` counts enclosing containers; reject a new container
        // past the shared MAX_JSON_DEPTH instead of recursing toward
        // a stack-overflow abort on hostile upstream text.
        if depth >= openproxy_core::json_depth::MAX_JSON_DEPTH
            && (c == b'{' as u16 || c == b'[' as u16)
        {
            return Err(());
        }
        if c == b'{' as u16 {
            self.parse_object(depth)
        } else if c == b'[' as u16 {
            self.parse_array(depth)
        } else if c == b'"' as u16 {
            self.parse_string().map(value_from_units)
        } else if c == b't' as u16 {
            self.literal(&u16s_value("true"))?;
            Ok(Value::Bool(true))
        } else if c == b'f' as u16 {
            self.literal(&u16s_value("false"))?;
            Ok(Value::Bool(false))
        } else if c == b'n' as u16 {
            self.literal(&u16s_value("null"))?;
            Ok(Value::Null)
        } else {
            self.parse_number()
        }
    }
    fn parse_object(&mut self, depth: usize) -> Result<Value, ()> {
        self.expect(b'{' as u16)?;
        self.ws();
        // (key_units, value) pairs; dedup by units, last value wins at first position.
        let mut pairs: Vec<(Vec<u16>, Value)> = Vec::new();
        let mut index: std::collections::HashMap<Vec<u16>, usize> =
            std::collections::HashMap::new();
        if self.peek() == Some(b'}' as u16) {
            self.pos += 1;
        } else {
            loop {
                self.ws();
                let key = self.parse_string_units()?;
                self.ws();
                self.expect(b':' as u16)?;
                let val = self.parse_value(depth + 1)?;
                if let Some(&i) = index.get(&key) {
                    pairs[i].1 = val;
                } else {
                    index.insert(key.clone(), pairs.len());
                    pairs.push((key, val));
                }
                self.ws();
                let c = self.peek().ok_or(())?;
                if c == b',' as u16 {
                    self.pos += 1;
                } else if c == b'}' as u16 {
                    self.pos += 1;
                    break;
                } else {
                    return Err(());
                }
            }
        }
        // Emit plain object when every key is well-formed; else $utf16obj.
        let mut all_ok = true;
        for (k, _) in &pairs {
            if String::from_utf16(k).is_err() {
                all_ok = false;
                break;
            }
        }
        if all_ok {
            let mut o = Map::new();
            for (k, v) in pairs {
                o.insert(String::from_utf16(&k).unwrap(), v);
            }
            Ok(Value::Object(o))
        } else {
            let entries: Vec<Value> = pairs
                .into_iter()
                .map(|(k, v)| Value::Array(vec![value_from_units_value(k), v]))
                .collect();
            let mut o = Map::new();
            o.insert("$utf16obj".into(), Value::Array(entries));
            Ok(Value::Object(o))
        }
    }
    fn parse_array(&mut self, depth: usize) -> Result<Value, ()> {
        self.expect(b'[' as u16)?;
        self.ws();
        let mut items = Vec::new();
        if self.peek() == Some(b']' as u16) {
            self.pos += 1;
            return Ok(Value::Array(items));
        }
        loop {
            items.push(self.parse_value(depth + 1)?);
            self.ws();
            let c = self.peek().ok_or(())?;
            if c == b',' as u16 {
                self.pos += 1;
            } else if c == b']' as u16 {
                self.pos += 1;
                break;
            } else {
                return Err(());
            }
        }
        Ok(Value::Array(items))
    }
    fn hex4(&mut self) -> Result<u16, ()> {
        let mut v: u32 = 0;
        for _ in 0..4 {
            let c = self.peek().ok_or(())?;
            let d = if (b'0' as u16..=b'9' as u16).contains(&c) {
                c - b'0' as u16
            } else if (b'a' as u16..=b'f' as u16).contains(&c) {
                c - b'a' as u16 + 10
            } else if (b'A' as u16..=b'F' as u16).contains(&c) {
                c - b'A' as u16 + 10
            } else {
                return Err(());
            };
            v = v * 16 + d as u32;
            self.pos += 1;
        }
        Ok(v as u16)
    }
    fn parse_string_units(&mut self) -> Result<Vec<u16>, ()> {
        self.expect(b'"' as u16)?;
        let mut out = Vec::new();
        loop {
            let c = self.peek().ok_or(())?;
            self.pos += 1;
            if c == b'"' as u16 {
                return Ok(out);
            } else if c == b'\\' as u16 {
                let e = self.peek().ok_or(())?;
                self.pos += 1;
                if e == b'"' as u16 {
                    out.push(0x22);
                } else if e == b'\\' as u16 {
                    out.push(0x5C);
                } else if e == b'/' as u16 {
                    out.push(0x2F);
                } else if e == b'b' as u16 {
                    out.push(0x08);
                } else if e == b'f' as u16 {
                    out.push(0x0C);
                } else if e == b'n' as u16 {
                    out.push(0x0A);
                } else if e == b'r' as u16 {
                    out.push(0x0D);
                } else if e == b't' as u16 {
                    out.push(0x09);
                } else if e == b'u' as u16 {
                    out.push(self.hex4()?);
                } else {
                    return Err(());
                }
            } else if (0x00..=0x1F).contains(&c) {
                return Err(());
            } else {
                out.push(c);
            }
        }
    }
    fn parse_string(&mut self) -> Result<Vec<u16>, ()> {
        self.parse_string_units()
    }
    fn parse_number(&mut self) -> Result<Value, ()> {
        let start = self.pos;
        if self.peek() == Some(b'-' as u16) {
            self.pos += 1;
        }
        let c = self.peek().ok_or(())?;
        if c == b'0' as u16 {
            self.pos += 1;
        } else if (b'1' as u16..=b'9' as u16).contains(&c) {
            while matches!(self.peek(), Some(d) if (b'0' as u16..=b'9' as u16).contains(&d)) {
                self.pos += 1;
            }
        } else {
            return Err(());
        }
        if self.peek() == Some(b'.' as u16) {
            self.pos += 1;
            let ds = self.pos;
            while matches!(self.peek(), Some(c) if (b'0' as u16..=b'9' as u16).contains(&c)) {
                self.pos += 1;
            }
            if self.pos == ds {
                return Err(());
            }
        }
        if self.peek() == Some(b'e' as u16) || self.peek() == Some(b'E' as u16) {
            self.pos += 1;
            if self.peek() == Some(b'+' as u16) || self.peek() == Some(b'-' as u16) {
                self.pos += 1;
            }
            let ds = self.pos;
            while matches!(self.peek(), Some(c) if (b'0' as u16..=b'9' as u16).contains(&c)) {
                self.pos += 1;
            }
            if self.pos == ds {
                return Err(());
            }
        }
        let text: String = self.units[start..self.pos]
            .iter()
            .map(|&u| char::from_u32(u as u32).unwrap_or('\u{FFFD}'))
            .collect();
        let n: f64 = text.parse().map_err(|_| ())?;
        Ok(js_values::js::number(n))
    }
}

/// `JSON.parse(str)` → Value, or `Err(())` on SyntaxError.
fn js_json_parse_value(units: &[u16]) -> Result<Value, ()> {
    let mut p = JsonParserEngine { units, pos: 0 };
    let v = p.parse_value(0)?;
    p.ws();
    if p.pos != units.len() {
        return Err(());
    }
    Ok(v)
}

fn value_from_units_value(units: Vec<u16>) -> Value {
    match String::from_utf16(&units) {
        Ok(s) => Value::String(s),
        Err(_) => {
            let mut o = Map::new();
            o.insert(
                "$utf16".into(),
                Value::Array(units.into_iter().map(Value::from).collect()),
            );
            Value::Object(o)
        }
    }
}
// ---- delta decoder --------------------------------------------------------------

const UNSAFE_SEGMENTS_ENGINE: [&str; 3] = ["__proto__", "constructor", "prototype"];

fn is_unsafe_units_value(u: &[u16]) -> bool {
    UNSAFE_SEGMENTS_ENGINE
        .iter()
        .any(|s| u == s.encode_utf16().collect::<Vec<_>>().as_slice())
}

/// `assertSafeValue` — recursive unsafe-key scan.
fn assert_safe_value_value(v: &Value) -> Result<(), String> {
    match v {
        Value::Array(a) => {
            for item in a {
                assert_safe_value_value(item)?;
            }
            Ok(())
        }
        Value::Object(o) => {
            if marker_value(v, "$utf16obj").is_some() {
                // $utf16obj keys are lone-surrogate strings — never the ASCII
                // unsafe names; recurse into values only.
                if let Some(entries) = o.get("$utf16obj").and_then(|e| e.as_array()) {
                    for pair in entries {
                        if let Some(arr) = pair.as_array() {
                            for item in arr.iter().skip(1) {
                                assert_safe_value_value(item)?;
                            }
                        }
                    }
                }
                return Ok(());
            }
            for (k, item) in o {
                if UNSAFE_SEGMENTS_ENGINE.contains(&k.as_str()) {
                    return Err(format!("Unsafe object key in ChatGPT Web delta: {}", k));
                }
                assert_safe_value_value(item)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// `appendValue(current, incoming)` — current is a real value (null/undefined
/// clone the incoming).
fn append_value_value(current: &Value, incoming: &Value) -> Result<Value, String> {
    assert_safe_value_value(incoming)?;
    if current.is_null() || is_undef_value(current) {
        return Ok(incoming.clone());
    }
    if js_typeof_value(current) == "string" && js_typeof_value(incoming) == "string" {
        let mut u = js_values::js::string_units(current).unwrap_or_default();
        u.extend(js_values::js::string_units(incoming).unwrap_or_default());
        return Ok(js_values::js::utf16_string(&u));
    }
    if let Value::Array(cur) = current {
        let mut result = cur.clone();
        if let Value::Array(inc) = incoming {
            for item in inc {
                result.push(item.clone());
            }
        } else {
            result.push(incoming.clone());
        }
        return Ok(Value::Array(result));
    }
    if is_record_value(current) && is_record_value(incoming) {
        let mut merged = match current {
            Value::Object(o) => o.clone(),
            _ => Map::new(),
        };
        if let Value::Object(io) = incoming {
            for (k, v) in io {
                merged.insert(k.clone(), v.clone());
            }
        }
        return Ok(Value::Object(merged));
    }
    Err(format!(
        "Cannot append ChatGPT Web delta values ({}, {})",
        js_typeof_value(current),
        js_typeof_value(incoming)
    ))
}

/// `pointerSegments(pointer)` — pointer as UTF-16 units.
fn pointer_segments_value(pointer: &[u16]) -> Result<Vec<Vec<u16>>, String> {
    if pointer.is_empty() {
        return Ok(Vec::new());
    }
    if pointer[0] != '/' as u16 {
        return Err(format!(
            "Invalid ChatGPT Web JSON Pointer: {}",
            units_str_value(pointer)
        ));
    }
    let mut segments = Vec::new();
    let mut cur: Vec<u16> = Vec::new();
    for &u in &pointer[1..] {
        if u == '/' as u16 {
            segments.push(std::mem::take(&mut cur));
        } else {
            cur.push(u);
        }
    }
    segments.push(cur);
    for seg in &mut segments {
        // ~1 → / then ~0 → ~ (RFC 6901 order).
        let mut out = Vec::with_capacity(seg.len());
        let mut i = 0;
        while i < seg.len() {
            if seg[i] == '~' as u16 && i + 1 < seg.len() && seg[i + 1] == '1' as u16 {
                out.push('/' as u16);
                i += 2;
            } else if seg[i] == '~' as u16 && i + 1 < seg.len() && seg[i + 1] == '0' as u16 {
                out.push('~' as u16);
                i += 2;
            } else {
                out.push(seg[i]);
                i += 1;
            }
        }
        *seg = out;
        if is_unsafe_units_value(seg) {
            return Err(format!(
                "Unsafe JSON Pointer segment: {}",
                units_str_value(seg)
            ));
        }
    }
    Ok(segments)
}

/// `arrayIndex(segment, length, allowEnd)` — segment as UTF-16 units.
fn array_index_value(segment: &[u16], length: usize, allow_end: bool) -> Result<usize, String> {
    if allow_end && segment == [b'-' as u16] {
        return Ok(length);
    }
    let valid = !segment.is_empty()
        && segment
            .iter()
            .all(|&u| (b'0' as u16..=b'9' as u16).contains(&u))
        && (segment.len() == 1 || segment[0] != '0' as u16);
    if !valid {
        return Err(format!(
            "Invalid ChatGPT Web array index: {}",
            units_str_value(segment)
        ));
    }
    let mut n: u128 = 0;
    for &u in segment {
        n = n * 10 + (u - '0' as u16) as u128;
        if n > 9_007_199_254_740_991 {
            break;
        }
    }
    // Number.isSafeInteger bound.
    if n > 9_007_199_254_740_991 {
        return Err(format!(
            "ChatGPT Web array index is out of bounds: {}",
            units_str_value(segment)
        ));
    }
    let len_i = length as i128;
    let upper = if allow_end { len_i } else { len_i - 1 };
    if n as i128 > upper {
        return Err(format!(
            "ChatGPT Web array index is out of bounds: {}",
            units_str_value(segment)
        ));
    }
    Ok(n as usize)
}

/// `requireOperation(value)` → op string units.
fn require_operation_value(value: &Value) -> Result<Vec<u16>, String> {
    if js_typeof_value(value) != "string" {
        return Err(format!(
            "Unsupported delta operation: {}",
            js_str_lossy_value(value)
        ));
    }
    let units = js_values::js::string_units(value).unwrap_or_default();
    const OPS_ENGINE: [&str; 4] = ["add", "append", "patch", "replace"];
    if !OPS_ENGINE
        .iter()
        .any(|op| units == op.encode_utf16().collect::<Vec<_>>().as_slice())
    {
        return Err(format!(
            "Unsupported delta operation: {}",
            units_str_value(&units)
        ));
    }
    Ok(units)
}

fn op_is_value(op: &[u16], name: &str) -> bool {
    op == name.encode_utf16().collect::<Vec<_>>().as_slice()
}

/// Mutable descent + leaf apply, mirroring applyAt/applyAtRoot/applyToArray/
/// applyToObject. `document` is the decoder's document slot.
fn apply_at_value(
    document: &mut Value,
    path: &[u16],
    operation: &[u16],
    value: &Value,
) -> Result<(), String> {
    assert_safe_value_value(value)?;
    let segments = pointer_segments_value(path)?;
    if segments.is_empty() {
        // applyAtRoot
        if op_is_value(operation, "add") || op_is_value(operation, "replace") {
            *document = value.clone();
            return Ok(());
        }
        if op_is_value(operation, "append") {
            let new_doc = append_value_value(document, value)?;
            *document = new_doc;
            return Ok(());
        }
        // patch
        let entries = match value {
            Value::Array(a) => a,
            _ => {
                return Err("ChatGPT Web patch value must be an array".into());
            }
        };
        for entry in entries {
            if !is_record_value(entry) {
                return Err(
                    "ChatGPT Web patch entry requires an explicit path and operation".into(),
                );
            }
            let p = member_get_value(entry, &ascii_units_value("p"));
            let p_units = match p {
                Some(v) if js_typeof_value(v) == "string" => {
                    js_values::js::string_units(v).unwrap_or_default()
                }
                _ => {
                    return Err(
                        "ChatGPT Web patch entry requires an explicit path and operation".into(),
                    );
                }
            };
            let o = member_get_value(entry, &ascii_units_value("o"));
            let op = require_operation_value(o.unwrap_or(&Value::Null))?;
            let v = member_get_value(entry, &ascii_units_value("v"))
                .cloned()
                .unwrap_or_else(js_values::js::undefined);
            apply_at_value(document, &p_units, &op, &v)?;
        }
        return Ok(());
    }

    descend_value(document, &segments, path, operation, value)
}

#[allow(clippy::too_many_arguments)]
fn descend_value(
    node: &mut Value,
    segs: &[Vec<u16>],
    path: &[u16],
    operation: &[u16],
    value: &Value,
) -> Result<(), String> {
    if segs.len() == 1 {
        let key = &segs[0];
        return match node {
            Value::Array(arr) => apply_to_array_value(arr, key, operation, value),
            v if is_record_value(v) => {
                let obj = v.as_object_mut().unwrap();
                apply_to_object_value(obj, key, operation, value)
            }
            _ => Err(format!(
                "ChatGPT Web delta path is not mutable: {}",
                units_str_value(path)
            )),
        };
    }
    let seg = &segs[0];
    match node {
        Value::Array(arr) => {
            // JS `parent[arrayIndex(seg, len, false)]` — arrayIndex errors
            // (invalid index / out of bounds) propagate unchanged.
            let idx = array_index_value(seg, arr.len(), false)?;
            descend_value(&mut arr[idx], &segs[1..], path, operation, value)
        }
        v if is_record_value(v) => {
            let obj = v.as_object_mut().unwrap();
            let found = obj
                .iter()
                .find(|(k, _)| k.encode_utf16().eq(seg.iter().copied()))
                .map(|(k, _)| k.clone());
            match found {
                Some(k) => descend_value(&mut obj[&k], &segs[1..], path, operation, value),
                None => Err(format!(
                    "ChatGPT Web delta path does not exist: {}",
                    units_str_value(path)
                )),
            }
        }
        _ => Err(format!(
            "ChatGPT Web delta path does not exist: {}",
            units_str_value(path)
        )),
    }
}

fn apply_to_array_value(
    target: &mut Vec<Value>,
    key: &[u16],
    operation: &[u16],
    value: &Value,
) -> Result<(), String> {
    if op_is_value(operation, "patch") {
        return Err("Nested ChatGPT Web patch is unsupported".into());
    }
    if op_is_value(operation, "add") {
        let idx = array_index_value(key, target.len(), true)?;
        target.insert(idx, value.clone());
        return Ok(());
    }
    let idx = array_index_value(key, target.len(), false)?;
    let new_val = if op_is_value(operation, "append") {
        append_value_value(&target[idx], value)?
    } else {
        value.clone()
    };
    target[idx] = new_val;
    Ok(())
}

fn apply_to_object_value(
    target: &mut Map<String, Value>,
    key: &[u16],
    operation: &[u16],
    value: &Value,
) -> Result<(), String> {
    if op_is_value(operation, "patch") {
        return Err("Nested ChatGPT Web patch is unsupported".into());
    }
    let existing = target
        .iter()
        .find(|(k, _)| k.encode_utf16().eq(key.iter().copied()))
        .map(|(k, _)| k.clone());
    if !op_is_value(operation, "add") && existing.is_none() {
        return Err(format!(
            "ChatGPT Web delta target does not exist: {}",
            units_str_value(key)
        ));
    }
    if op_is_value(operation, "append") {
        // hasOwn guaranteed for non-add; append on existing key.
        let k = existing.unwrap_or_default();
        let cur = target
            .get(&k)
            .cloned()
            .unwrap_or_else(js_values::js::undefined);
        let nv = append_value_value(&cur, value)?;
        target.insert(k, nv);
    } else {
        // add/replace → cloneValue; key may be new (lossy for lone surrogates).
        let k = existing.unwrap_or_else(|| units_str_value(key));
        target.insert(k, value.clone());
    }
    Ok(())
}

/// `applyDelta(value)` on decoder state fields.
fn apply_delta_value(
    document: &mut Value,
    last_path: &mut Value,
    last_operation: &mut Value,
    value: &Value,
) -> Result<(), String> {
    if !is_record_value(value) {
        return Err("ChatGPT Web delta payload must be an object".into());
    }
    let p_member = member_get_value(value, &ascii_units_value("p"));
    let path_val = match p_member {
        Some(v) => v.clone(),
        None => last_path.clone(),
    };
    let o_member = member_get_value(value, &ascii_units_value("o"));
    let op_val = match o_member {
        Some(v) => {
            let units = require_operation_value(v)?;
            js_values::js::utf16_string(&units)
        }
        None => last_operation.clone(),
    };
    if js_typeof_value(&path_val) != "string" || op_val.is_null() {
        return Err("ChatGPT Web delta requires a current or inherited path and operation".into());
    }
    let path_units = js_values::js::string_units(&path_val).unwrap_or_default();
    let op_units = js_values::js::string_units(&op_val).unwrap_or_default();
    *last_path = path_val;
    *last_operation = op_val;
    let v = member_get_value(value, &ascii_units_value("v"))
        .cloned()
        .unwrap_or_else(js_values::js::undefined);
    apply_at_value(document, &path_units, &op_units, &v)
}

// ---- SSE event parser ------------------------------------------------------------

struct SseEventEngine {
    event: Vec<u16>,
    data: Vec<u16>,
    json: Option<Value>,
    done: bool,
}

/// `parseChatGptWebEncodedItem(encodedItem)`.
#[allow(unused_assignments)] // trailing dispatch_events!() resets state it never re-reads
pub fn parse_chatgpt_web_encoded_item_value(encoded_item: &Value) -> Result<Value, String> {
    let raw = match js_typeof_value(encoded_item) {
        "string" => js_values::js::string_units(encoded_item).unwrap_or_default(),
        "object" if encoded_item.is_null() => {
            return Err("TypeError: Cannot read properties of null (reading 'replace')".into());
        }
        "undefined" => {
            return Err(
                "TypeError: Cannot read properties of undefined (reading 'replace')".into(),
            );
        }
        _ => {
            return Err("TypeError: encodedItem.replace is not a function".into());
        }
    };
    // replace(/\r\n?/g, "\n")
    let mut norm: Vec<u16> = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == '\r' as u16 {
            norm.push('\n' as u16);
            i += if i + 1 < raw.len() && raw[i + 1] == '\n' as u16 {
                2
            } else {
                1
            };
        } else {
            norm.push(raw[i]);
            i += 1;
        }
    }
    // split("\n")
    let mut lines: Vec<Vec<u16>> = vec![Vec::new()];
    for &u in &norm {
        if u == '\n' as u16 {
            lines.push(Vec::new());
        } else {
            lines.last_mut().unwrap().push(u);
        }
    }

    let mut events: Vec<SseEventEngine> = Vec::new();
    let mut event_name: Vec<u16> = ascii_units_value("message");
    let mut data_lines: Vec<Vec<u16>> = Vec::new();
    let mut has_data = false;

    macro_rules! dispatch_events {
        () => {{
            if !has_data {
                event_name = ascii_units_value("message");
                data_lines = Vec::new();
            } else {
                let mut data: Vec<u16> = Vec::new();
                for (j, dl) in data_lines.iter().enumerate() {
                    if j > 0 {
                        data.push('\n' as u16);
                    }
                    data.extend(dl.iter().copied());
                }
                let done = data == ascii_units_value("[DONE]");
                let json = if done {
                    None
                } else {
                    js_json_parse_value(&data).ok()
                };
                events.push(SseEventEngine {
                    event: std::mem::take(&mut event_name),
                    data,
                    json,
                    done,
                });
                event_name = ascii_units_value("message");
                data_lines = Vec::new();
                has_data = false;
            }
        }};
    }

    for line in &lines {
        if line.is_empty() {
            dispatch_events!();
            continue;
        }
        if line[0] == ':' as u16 {
            continue;
        }
        let colon = line.iter().position(|&u| u == ':' as u16);
        let (field, mut value): (&[u16], Vec<u16>) = match colon {
            Some(c) => (&line[..c], line[c + 1..].to_vec()),
            None => (line, Vec::new()),
        };
        if value.first() == Some(&(' ' as u16)) {
            value.remove(0);
        }
        if field == ascii_units_value("event").as_slice() {
            event_name = if value.is_empty() {
                ascii_units_value("message")
            } else {
                value
            };
        } else if field == ascii_units_value("data").as_slice() {
            data_lines.push(value);
            has_data = true;
        }
    }
    dispatch_events!();

    let out: Vec<Value> = events
        .into_iter()
        .map(|e| {
            let mut o = Map::new();
            o.insert("event".into(), js_values::js::utf16_string(&e.event));
            o.insert("data".into(), js_values::js::utf16_string(&e.data));
            if let Some(j) = e.json {
                o.insert("json".into(), j);
            }
            o.insert("done".into(), Value::Bool(e.done));
            Value::Object(o)
        })
        .collect();
    Ok(Value::Array(out))
}

// ---- decoder state ----------------------------------------------------------------

fn state_new() -> Value {
    let mut o = Map::new();
    o.insert("document".into(), Value::Null);
    o.insert("lastPath".into(), Value::Null);
    o.insert("lastOperation".into(), Value::Null);
    o.insert("streamDone".into(), Value::Bool(false));
    Value::Object(o)
}

fn state_get<'a>(state: &'a Value, key: &str) -> Option<&'a Value> {
    state.as_object()?.get(key)
}

/// `decoderInit()` — fresh decoder state.
pub fn decoder_init() -> Result<Value, String> {
    Ok(state_new())
}

/// `decoderSnapshot(state)` → cloneValue(document).
pub fn decoder_snapshot(state: &Value) -> Result<Value, String> {
    Ok(state_get(state, "document").cloned().unwrap_or(Value::Null))
}

/// `decoderIngest(state, encodedItem)` → {state, events, changed, done} on
/// success; {state, error} on failure. The state is ALWAYS the post-ingest
/// (possibly partially-mutated) state — the JS original keeps mutations
/// applied before a throw, and `snapshot()` observes them.
pub fn decoder_ingest(state: &Value, encoded_item: &Value) -> Result<Value, String> {
    let events_val = match parse_chatgpt_web_encoded_item_value(encoded_item) {
        Ok(v) => v,
        Err(e) => {
            // Parse failure happens before any mutation → state unchanged.
            let mut o = Map::new();
            o.insert("state".into(), state.clone());
            o.insert("error".into(), Value::String(e));
            return Ok(Value::Object(o));
        }
    };
    let events = events_val.as_array().cloned().unwrap_or_default();

    let mut document = state_get(state, "document").cloned().unwrap_or(Value::Null);
    let mut last_path = state_get(state, "lastPath").cloned().unwrap_or(Value::Null);
    let mut last_operation = state_get(state, "lastOperation")
        .cloned()
        .unwrap_or(Value::Null);
    let mut stream_done = matches!(state_get(state, "streamDone"), Some(Value::Bool(true)));
    let mut changed = false;
    let mut error: Option<String> = None;

    for event in &events {
        let ev_name = member_get_value(event, &ascii_units_value("event"))
            .and_then(js_values::js::string_units)
            .unwrap_or_default();
        if ev_name == ascii_units_value("delta_encoding") {
            // event.json !== "v1" — absent json → undefined ≠ "v1".
            let json = member_get_value(event, &ascii_units_value("json"));
            let is_v1 = matches!(json, Some(v) if js_typeof_value(v) == "string"
                && js_values::js::string_units(v).unwrap_or_default() == ascii_units_value("v1"));
            if !is_v1 {
                let shown = json.map(js_str_lossy).unwrap_or_else(|| "undefined".into());
                error = Some(format!("Unsupported ChatGPT Web delta encoding: {}", shown));
                break;
            }
            document = Value::Null;
            last_path = Value::Null;
            last_operation = Value::Null;
            stream_done = false;
            continue;
        }
        if ev_name == ascii_units_value("delta") {
            let json = member_get_value(event, &ascii_units_value("json"))
                .cloned()
                .unwrap_or_else(js_values::js::undefined);
            match apply_delta_value(&mut document, &mut last_path, &mut last_operation, &json) {
                Ok(()) => changed = true,
                Err(e) => {
                    error = Some(e);
                    break;
                }
            }
        }
        let done = matches!(
            member_get_value(event, &ascii_units_value("done")),
            Some(Value::Bool(true))
        );
        if done {
            stream_done = true;
        }
    }

    let mut new_state = Map::new();
    new_state.insert("document".into(), document);
    new_state.insert("lastPath".into(), last_path);
    new_state.insert("lastOperation".into(), last_operation);
    new_state.insert("streamDone".into(), Value::Bool(stream_done));

    let mut out = Map::new();
    out.insert("state".into(), Value::Object(new_state));
    if let Some(e) = error {
        out.insert("error".into(), Value::String(e));
        return Ok(Value::Object(out));
    }
    out.insert("events".into(), events_val);
    out.insert("changed".into(), Value::Bool(changed));
    out.insert("done".into(), Value::Bool(stream_done));
    Ok(Value::Object(out))
}
