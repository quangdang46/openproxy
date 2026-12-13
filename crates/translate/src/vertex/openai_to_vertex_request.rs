#![forbid(unsafe_code)]

//! OpenAI → Vertex request translation (delegates to the in-crate Gemini engine, then Vertex post-processing).

use serde_json::Value;

/// `DEFAULT_THINKING_VERTEX_SIGNATURE` from
/// `open-sse/config/defaultThinkingSignature.js`.
const VERTEX_SIGNATURE: &str = "CloBjz1rX5+yg1ILh/Ag+suum5k1f/9m/hI0XDQ33lsQIYnOHLn9KZwN0C7E4jgep5MzZvz5Se1Z1xxYrA1+Iz0Il4tabBhaDfMKNa5dGdEA3KnikfjfIpMlPaAKaQGPPWtf2hodPdBgguiZqDn+Qz2LwGEqHVJ16LVBUpeSx7UnYBLSwio8cyNy0jPijOh5QXKLTeHVdO2tKKcCCrtG2JCW3dOSrW2qA8eyAg40iQUnMNECjbcjkqB1+zrab7jX9ILwg7L9OgqYAQGPPWtfT4nzaPzSkXePAa920abYxPs3fg/RHDlg8PUVFLa+ko6qOjt7nXJTMxN0cpCwUCFX7eHHcMnA6vApyA/rXvJiAABkHZ3HilAktXRtxr/thHU0H8/4H5gT3kzoQcq9aMznrKomd3ct0mFi0ioSKnOEfoY1Mrfj00p/ZWm0tT7Wrjcm3BQXZ+T9Vrb94k+6CjtcEBrGCq8BAY89a1/vTMczqwB1NP3HCCuBdnds2vDXkj6XAYaXjsjmik8tGqwMKHz8R9RAWsx6SO6pkGEpXXpRzAaUx6c+aofsL/z1xOcN7ArCAa6uEeQKEgNngZuCP05p4+9P95epVmgOjFa4KfsPnyg+NKUkEFmpPSDrIRyMT+xERlclVcCI98/u7i8a9+vTbgzl8TRFYryClNH37K1ye5i6kqSGDUcMyiEasjke5BxbUh3i6wqMAgGPPWtfk+A+iY38QAldu117FEkTIkzbYOIt67lk9c6Ou3Y3Ct8TFHFw5QwGfSFc0YWjeTFHdm9UdV5jPK35p6VfhiRSva3w2+JLIHb4jvv5HutZPOJ3yQTt/+hUDj80oMNMbwnxNZvCEdzKS+D9vwmTACAm5H0ZetBSH2gPJXnhhuQo9AegS3wIWVR2a5k643Vx9r4u4pOvij4476lxKswIHvqsjL4jnTzRCvd44G6dn7vD0ENGb1K/i+dMRQMcOBaOxPN0ynk9bKxXWRDbZ+Rhakfr+y74z+6eYCdRPVqO9I7s+riilFuRIfaQ+U6/vuVKGIWEVKCfZZi0z6H5Xgz1xmse0u0AsittDlIKxwEBjz1rX783A0vehvUeabRia+/pX46IsN5efTAxFEBUeUce3jLuXIghkMV2b8KNhUs2G0aZldDDewRQbkluQabBMDT82N5I7reJP0VZgLIKccCL5DoGv1J7YWM2npLMIgZ6aP8aSlT3PFFJ0IXbUZUrzduczmIm6nzAJf9zxmq1aIFYw8YrgW8RjUdy0UvUmRoBEShSGUrvsyaRTl7J//KJW5utIPunFMu53GPWLidCFHzM1QA3Cj1+4zv5UXajP/V92RQayWbzCvYBAY89a1+yzoVSWukUGH7kX71Tg9dx7HA7OyKYwnYaqekG98zJfcUM/3KoiiiotW5t4xYu//ksEl36bSWvUHsRnxGByg+3WYdnZqKg0AtdRB/EXbI5PsjvS5ko96bkjSuFkY3TjHGwAM2B94K6/t6OTE/NBbxCsY9sT4d+1sbFv/iyfmfCnfvJaSzGmC9CDWKy4iqQ/vBNWps9j1JXk0p5uPAYC2BaMkxl5xoTVZqI3zAuRtQF5JLmPPy+PdqOgFxMKcLGNhwp7dbhIFLF68vCYQ9CL0NnK2d3CFk1UFVYxsi1TsolR1xahe/Rxt5HZDz/z65nevrQ";

fn is_undefined(v: &Value) -> bool {
    v.as_object()
        .is_some_and(|o| o.len() == 1 && o.get("$undefined") == Some(&Value::Bool(true)))
}

/// JS truthiness for the JSON-domain values this port can see. Wire markers
/// unwrap to their JS semantics first: `$undefined`→undefined, `$num`→number,
/// `$utf16`→string, `$bigint`→bigint; `$map`/`$set`/`$bytes` are objects.
fn js_truthy(v: &Value) -> bool {
    if is_undefined(v) {
        return false;
    }
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) => true,
        Value::Object(m) if m.len() == 1 => {
            if m.contains_key("$num") {
                return js_values::js::as_number(v)
                    .map(|f| f != 0.0 && !f.is_nan())
                    .unwrap_or(false);
            }
            if m.contains_key("$utf16") {
                return js_values::js::string_units(v).is_some_and(|u| !u.is_empty());
            }
            if let Some(Value::String(digits)) = m.get("$bigint") {
                return digits != "0";
            }
            true
        }
        Value::Object(_) => true,
    }
}

/// `key in obj` for the JSON domain. `in` includes the prototype chain, but
/// plain JSON objects have no interesting prototypes — an own-property check
/// is faithful. V8 throws `Cannot use 'in' operator to search for 'k' in X`
/// when the RHS is a primitive.
fn has_prop(obj: &Value, key: &str) -> Result<bool, String> {
    match obj {
        Value::Object(m) => Ok(m.contains_key(key)),
        Value::Array(_) => Ok(false),
        Value::Null => Err(format!(
            "Cannot use 'in' operator to search for '{key}' in null"
        )),
        v if is_undefined(v) => Err(format!(
            "Cannot use 'in' operator to search for '{key}' in undefined"
        )),
        Value::Bool(b) => Err(format!(
            "Cannot use 'in' operator to search for '{key}' in {b}"
        )),
        Value::Number(n) => Err(format!(
            "Cannot use 'in' operator to search for '{key}' in {n}"
        )),
        Value::String(s) => Err(format!(
            "Cannot use 'in' operator to search for '{key}' in {s}"
        )),
    }
}

/// Read `part.<field>` where `part` is a `&mut Value` element of a parts
/// array. `null`/`undefined` receivers throw the V8 TypeError; primitives
/// yield "no value" (JS boxes them → property is undefined).
fn part_field<'a>(part: &'a mut Value, field: &str) -> Result<Option<&'a mut Value>, String> {
    match part {
        Value::Null => Err(format!(
            "Cannot read properties of null (reading '{field}')"
        )),
        v if is_undefined(v) => Err(format!(
            "Cannot read properties of undefined (reading '{field}')"
        )),
        Value::Object(m) => Ok(m.get_mut(field)),
        _ => Ok(None),
    }
}

/// One iteration of the parts loop body (`for (const part of turn.parts)`).
fn process_part(part: &mut Value) -> Result<(), String> {
    // `if (part.thoughtSignature !== undefined)` — a present key holding
    // JS `undefined` (the $undefined marker) reads as undefined → skip;
    // any other present value (including null) is overwritten.
    let sig_defined = match part_field(part, "thoughtSignature")? {
        Some(v) => !is_undefined(v),
        None => false,
    };
    if sig_defined && let Value::Object(m) = part {
        m.insert(
            "thoughtSignature".to_string(),
            Value::String(VERTEX_SIGNATURE.to_string()),
        );
    }

    // `if (part.functionCall && "id" in part.functionCall) delete ...id`
    // then the same for `functionResponse` — sequential, in source order.
    for field in ["functionCall", "functionResponse"] {
        // Re-borrow per field: `part_field` returns &mut into part.
        let proceed = match part_field(part, field)? {
            Some(v) if js_truthy(v) => has_prop(v, "id")?,
            _ => false,
        };
        if !proceed {
            continue;
        }
        // `delete part.<field>.id` — JS delete preserves key order, so use
        // shift_remove (Map::remove is swap_remove under preserve_order and
        // would reorder the remaining keys).
        if let Some(Value::Object(fcm)) = part_field(part, field)? {
            fcm.shift_remove("id");
        }
    }
    Ok(())
}

/// One iteration of the contents loop body.
fn process_turn(turn: &mut Value) -> Result<(), String> {
    // `if (!Array.isArray(turn.parts)) continue;` — the `turn.parts` read
    // itself throws on null/undefined turns.
    let parts = match part_field(turn, "parts")? {
        Some(v @ Value::Array(_)) => v,
        _ => return Ok(()),
    };
    let Value::Array(items) = parts else {
        return Ok(());
    };
    for part in items.iter_mut() {
        process_part(part)?;
    }
    Ok(())
}

/// Port of `postProcessForVertex` (`openai-to-vertex.js:12`).
fn post_process_for_vertex(body: &mut Value) -> Result<(), String> {
    // `if (!body?.contents) return body;` — `?.` yields undefined on
    // null/undefined; reads on other primitives yield undefined too.
    let contents = match body {
        Value::Null => return Ok(()),
        v if is_undefined(v) => return Ok(()),
        Value::Object(m) => match m.get_mut("contents") {
            Some(c) if !is_undefined(c) => c,
            _ => return Ok(()),
        },
        _ => return Ok(()),
    };
    if !js_truthy(contents) {
        return Ok(());
    }

    // `for (const turn of body.contents)` — the JS iteration protocol.
    // Mutations must reach `body`, so arrays/sets iterate in place; string
    // code points and $map pair-arrays yield temporaries exactly like JS
    // (mutating a yielded Map pair does not write back to the Map).
    match contents {
        Value::Array(turns) => {
            for turn in turns.iter_mut() {
                process_turn(turn)?;
            }
        }
        Value::String(s) => {
            for c in s.chars() {
                let mut turn = Value::String(c.to_string());
                process_turn(&mut turn)?;
            }
        }
        Value::Object(m) if m.len() == 1 => {
            if m.contains_key("$map") {
                let pairs = match m.get("$map") {
                    Some(Value::Array(p)) => p.clone(),
                    _ => return Err("body.contents is not iterable".to_string()),
                };
                for p in pairs {
                    let mut turn = match p {
                        Value::Array(ab) if ab.len() == 2 => {
                            Value::Array(vec![ab[0].clone(), ab[1].clone()])
                        }
                        other => other,
                    };
                    process_turn(&mut turn)?;
                }
            } else if m.contains_key("$set") {
                match m.get_mut("$set") {
                    Some(Value::Array(items)) => {
                        for turn in items.iter_mut() {
                            process_turn(turn)?;
                        }
                    }
                    _ => return Err("body.contents is not iterable".to_string()),
                }
            } else {
                return Err("body.contents is not iterable".to_string());
            }
        }
        _ => return Err("body.contents is not iterable".to_string()),
    }
    Ok(())
}

/// Port of `openaiToVertexRequest` (`openai-to-vertex.js:37`).
pub fn openai_to_vertex_request_value(
    model: Value,
    body: Value,
    stream: Value,
    credentials: Value,
    entropy: Value,
) -> Result<Value, String> {
    let mut gemini = crate::gemini::openai_to_gemini_request::openai_to_gemini_request_value(
        model,
        body,
        stream,
        credentials,
        entropy,
    )?;
    post_process_for_vertex(&mut gemini)?;
    Ok(gemini)
}

/// Typed wrapper over the `openai_to_vertex_request_value` engine (former micro-crate lib API).
pub fn openai_to_vertex_request(
    model: &Value,
    body: &Value,
    stream: &Value,
    credentials: &Value,
    entropy: &Value,
) -> Result<Value, String> {
    openai_to_vertex_request_value(
        model.clone(),
        body.clone(),
        stream.clone(),
        credentials.clone(),
        entropy.clone(),
    )
}
