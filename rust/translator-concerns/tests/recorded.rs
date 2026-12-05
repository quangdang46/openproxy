//! Replay the rust-anything recorded corpus (`cases.jsonl`, staged oracle
//! contract) through the typed API.
//!
//! `Value` arguments pass through verbatim (markers keep their JS meaning).
//! Skips — JS-only coercions the typed signatures cannot express:
//!
//! - `&str` parameters given non-string args (numbers, objects, `null`,
//!   `undefined`) — the JS original string-coerces or branches on typeof.
//! - `Option<f64>` budgets given non-number args (JS `Number()` coercion).
//! - `Option<bool>`/`Option<&str>` args given wrong-typed values.
//!
//! Clock-dependent ids (`fallbackToolCallId`,
//! `openAICompletionToClaudeMessage`) replay with `Entropy::now_ms` set to
//! the pinned record clock from `pinned.json`.

use serde_json::{Value, json};
use std::sync::LazyLock;

use concerns_rs::js::{self, string_units};
use concerns_rs::{
    DataUri, Entropy, KiroValidation, ParsedSuffix, ThinkingOverride,
    apply_thinking, apply_thinking_edits, budget_to_effort, budget_to_level,
    canonicalize_kiro_conversation, capture_thinking, collapse_text_parts,
    default_claude_tool_type, effort_to_budget, effort_to_thinking_level,
    encode_data_uri, ensure_tool_call_ids, ensure_tool_call_ids_edits,
    extract_reasoning_text, extract_thinking, fallback_tool_call_id,
    fix_missing_tool_responses, fix_missing_tool_responses_edits,
    generate_tool_call_id, get_tool_call_ids, has_tool_results,
    kiro_empty_user_content, lift_reasoning_aliases, normalize_kiro_tool_specs,
    open_ai_completion_to_claude_message, parse_data_uri, parse_suffix,
    reasoning_delta, safe_parse_json, should_default_claude_tool_type,
    strip_thinking_suffix, strip_unsupported_modalities,
    strip_unsupported_modalities_edits, strip_unsupported_params,
    strip_unsupported_params_edits, to_open_ai_finish, to_open_ai_usage,
    from_open_ai_finish, build_usage, validate_kiro_conversation,
};

const CASES: &str = include_str!("../cases.jsonl");

/// `pinned.json` — the clock `record` ran under.
static PINNED_NOW: LazyLock<f64> = LazyLock::new(|| {
    serde_json::from_str::<Value>(include_str!("../pinned.json"))
        .ok()
        .and_then(|v| v.get("now_ms")?.as_f64())
        .unwrap_or(1_700_000_000_000.0)
});

#[derive(Debug)]
enum Out {
    Skip,
    Match,
    Mismatch(String),
    PortErr(String),
}

impl From<String> for Out {
    fn from(e: String) -> Self {
        Out::PortErr(e)
    }
}

fn is_undef(v: &Value) -> bool {
    js::is_undefined(v)
}

fn js_string(v: &Value) -> String {
    string_units(v)
        .map(|u| String::from_utf16_lossy(&u))
        .unwrap_or_default()
}

fn js_num(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::Object(o) if o.len() == 1 => match o.get("$num")?.as_str()? {
            "NaN" => Some(f64::NAN),
            "Infinity" => Some(f64::INFINITY),
            "-Infinity" => Some(f64::NEG_INFINITY),
            "-0" => Some(-0.0),
            s => s.parse::<f64>().ok(),
        },
        _ => None,
    }
}

/// A required `Value` arg: absent → JS `undefined` marker (arguments the JS
/// original reads as `undefined`).
fn req(args: &[Value], i: usize) -> Value {
    args.get(i).cloned().unwrap_or_else(js::undefined)
}

/// An optional `Value` arg: absent or `undefined` → `None`; everything else
/// (including `null`) → `Some`.
fn optv(args: &[Value], i: usize) -> Option<&Value> {
    args.get(i).filter(|v| !is_undef(v))
}

/// `&str` arg: plain string or `$utf16` marker → lossy `String`.
fn str_arg(args: &[Value], i: usize) -> Result<String, Out> {
    string_units(&req(args, i))
        .map(|u| String::from_utf16_lossy(&u))
        .ok_or(Out::Skip)
}

/// `Option<f64>` arg: absent/`undefined`/`null` → `None`; number or `$num`
/// marker → `Some`; anything else → skip (JS `Number()` coercion).
fn opt_f64(args: &[Value], i: usize) -> Result<Option<f64>, Out> {
    match args.get(i) {
        None => Ok(None),
        Some(v) if is_undef(v) || v.is_null() => Ok(None),
        Some(v) => js_num(v).map(Some).ok_or(Out::Skip),
    }
}

/// `Option<bool>` arg.
fn opt_bool(args: &[Value], i: usize) -> Result<Option<bool>, Out> {
    match args.get(i) {
        None => Ok(None),
        Some(v) if is_undef(v) || v.is_null() => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        _ => Err(Out::Skip),
    }
}

/// `Option<&str>` arg.
fn opt_str(args: &[Value], i: usize) -> Result<Option<String>, Out> {
    match args.get(i) {
        None => Ok(None),
        Some(v) if is_undef(v) || v.is_null() => Ok(None),
        Some(v) => string_units(v)
            .map(|u| Some(String::from_utf16_lossy(&u)))
            .ok_or(Out::Skip),
    }
}

// ---------------------------------------------------------------------------
// Result comparison
// ---------------------------------------------------------------------------

/// What the typed API produced, before comparison with the recorded `ok`.
enum Got {
    V(Value),
    S(String),
    B(bool),
    OptNum(Option<f64>),
    OptStr(Option<String>),
    Uri(Option<DataUri>),
    Suffix(ParsedSuffix),
    Kiro(KiroValidation),
    OptV(Option<Value>),
    Ids(Vec<Value>),
}

fn override_to_value(o: &ThinkingOverride) -> Value {
    match o {
        ThinkingOverride::Disabled => json!({"mode": "none"}),
        ThinkingOverride::Auto => json!({"mode": "auto"}),
        ThinkingOverride::Level(l) => json!({"mode": "level", "level": l}),
        ThinkingOverride::Budget(b) => json!({"mode": "budget", "budget": js::number(*b)}),
        ThinkingOverride::Other(v) => v.clone(),
    }
}

fn num_eq(a: &Value, b: &Value) -> bool {
    match (js_num(a), js_num(b)) {
        (Some(x), Some(y)) => x == y || (x.is_nan() && y.is_nan()),
        _ => false,
    }
}

fn got_cmp(got: Got, exp: &Value) -> Out {
    let bad = |msg: String| Out::Mismatch(msg);
    match got {
        Got::V(g) => {
            if &g == exp {
                Out::Match
            } else {
                bad(format!("expected {exp:?}, got {g:?}"))
            }
        }
        Got::S(g) => {
            if js_string(exp) == g {
                Out::Match
            } else {
                bad(format!("expected {exp:?}, got {g:?}"))
            }
        }
        Got::B(g) => {
            if exp.as_bool() == Some(g) {
                Out::Match
            } else {
                bad(format!("expected {exp:?}, got {g:?}"))
            }
        }
        Got::OptNum(g) => match g {
            None => {
                if exp.is_null() || is_undef(exp) {
                    Out::Match
                } else {
                    bad(format!("expected {exp:?}, got undefined"))
                }
            }
            Some(n) => {
                let gv = js::number(n);
                if num_eq(&gv, exp) || gv == *exp {
                    Out::Match
                } else {
                    bad(format!("expected {exp:?}, got {gv:?}"))
                }
            }
        },
        Got::OptStr(g) => match g {
            None => {
                if exp.is_null() {
                    Out::Match
                } else {
                    bad(format!("expected {exp:?}, got null"))
                }
            }
            Some(s) => {
                if js_string(exp) == s {
                    Out::Match
                } else {
                    bad(format!("expected {exp:?}, got {s:?}"))
                }
            }
        },
        Got::Uri(g) => {
            let gv = match g {
                None => Value::Null,
                Some(u) => json!({"mimeType": u.mime_type, "base64": u.base64}),
            };
            if gv == *exp {
                Out::Match
            } else {
                bad(format!("expected {exp:?}, got {gv:?}"))
            }
        }
        Got::Suffix(g) => {
            let gv = json!({
                "cleanModel": g.clean_model,
                "override": g.override_.as_ref().map(override_to_value).unwrap_or(Value::Null),
            });
            if gv == *exp {
                Out::Match
            } else {
                bad(format!("expected {exp:?}, got {gv:?}"))
            }
        }
        Got::Kiro(g) => {
            let gv = json!({"valid": g.valid, "errors": g.errors});
            if gv == *exp {
                Out::Match
            } else {
                bad(format!("expected {exp:?}, got {gv:?}"))
            }
        }
        Got::OptV(g) => {
            let gv = g.unwrap_or(Value::Null);
            if gv == *exp {
                Out::Match
            } else {
                bad(format!("expected {exp:?}, got {gv:?}"))
            }
        }
        Got::Ids(items) => {
            let gv = Value::Array(items);
            if gv == *exp {
                Out::Match
            } else {
                bad(format!("expected {exp:?}, got {gv:?}"))
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Dispatch
// ---------------------------------------------------------------------------

fn run(fname: &str, args: &[Value], expected: Option<&Value>) -> Out {
    let Some(exp) = expected else { return Out::Skip };
    let res: Result<Got, Out> = (|| {
        Ok(match fname {
            "toOpenAIFinish" => Got::V(to_open_ai_finish(&req(args, 0), &str_arg(args, 1)?)?),
            "fromOpenAIFinish" => Got::V(from_open_ai_finish(&req(args, 0), &str_arg(args, 1)?)?),
            "encodeDataUri" => Got::S(encode_data_uri(&str_arg(args, 0)?, &str_arg(args, 1)?)?),
            "parseDataUri" => Got::Uri(parse_data_uri(&str_arg(args, 0)?)?),
            "safeParseJSON" => Got::V(safe_parse_json(&str_arg(args, 0)?, &req(args, 1))?),
            "kiroEmptyUserContent" => {
                let b = match args.first() {
                    Some(Value::Bool(b)) => *b,
                    _ => return Err(Out::Skip),
                };
                Got::S(kiro_empty_user_content(b)?)
            }
            "normalizeKiroToolSpecs" => Got::V(normalize_kiro_tool_specs(&req(args, 0))?),
            "validateKiroConversation" => Got::Kiro(validate_kiro_conversation(
                &req(args, 0),
                &req(args, 1),
                optv(args, 2),
            )?),
            "canonicalizeKiroConversation" => {
                Got::V(canonicalize_kiro_conversation(optv(args, 0))?)
            }
            "collapseTextParts" => Got::V(collapse_text_parts(&req(args, 0), optv(args, 1))?),
            "reasoningDelta" => Got::V(reasoning_delta(&req(args, 0), opt_bool(args, 1)?)?),
            "liftReasoningAliases" => Got::V(lift_reasoning_aliases(&req(args, 0))?),
            "extractReasoningText" => Got::S(extract_reasoning_text(&req(args, 0))?),
            "effortToBudget" => Got::OptNum(effort_to_budget(&str_arg(args, 0)?)?),
            "effortToThinkingLevel" => Got::S(effort_to_thinking_level(&str_arg(args, 0)?)?),
            "budgetToLevel" => Got::OptStr(budget_to_level(opt_f64(args, 0)?)),
            "budgetToEffort" => Got::OptStr(budget_to_effort(opt_f64(args, 0)?)),
            "stripThinkingSuffix" => Got::S(strip_thinking_suffix(&str_arg(args, 0)?)?),
            "parseSuffix" => Got::Suffix(parse_suffix(&str_arg(args, 0)?)?),
            "extractThinking" => Got::OptV(extract_thinking(&req(args, 0))?),
            "captureThinking" => Got::OptV(capture_thinking(&req(args, 0))?),
            "generateToolCallId" => Got::S(generate_tool_call_id(
                opt_f64(args, 0)?,
                opt_f64(args, 1)?,
                opt_str(args, 2)?.as_deref(),
            )?),
            "getToolCallIds" => Got::Ids(get_tool_call_ids(&req(args, 0))?),
            "hasToolResults" => Got::B(has_tool_results(&req(args, 0), &req(args, 1))?),
            "defaultClaudeToolType" => Got::V(default_claude_tool_type(&req(args, 0))?),
            "shouldDefaultClaudeToolType" => Got::B(should_default_claude_tool_type(
                &req(args, 0),
                &req(args, 1),
                &req(args, 2),
                &req(args, 3),
            )?),
            "buildUsage" => Got::V(build_usage(&req(args, 0))?),
            "toOpenAIUsage" => Got::V(to_open_ai_usage(&req(args, 0), &req(args, 1))?),
            "openAICompletionToClaudeMessage" => Got::V(
                open_ai_completion_to_claude_message(
                    &req(args, 0),
                    Some(&Entropy::new(Some(*PINNED_NOW))),
                )?,
            ),
            "fallbackToolCallId" => Got::S(fallback_tool_call_id(
                optv(args, 0),
                Some(&Entropy::new(Some(*PINNED_NOW))),
            )?),
            "ensureToolCallIds" => Got::V(ensure_tool_call_ids(&req(args, 0))?),
            "ensureToolCallIdsEdits" => Got::V(ensure_tool_call_ids_edits(&req(args, 0))?),
            "fixMissingToolResponses" => Got::V(fix_missing_tool_responses(&req(args, 0))?),
            "fixMissingToolResponsesEdits" => {
                Got::V(fix_missing_tool_responses_edits(&req(args, 0))?)
            }
            "stripUnsupportedModalities" => Got::V(strip_unsupported_modalities(
                &req(args, 0),
                &str_arg(args, 1)?,
                &req(args, 2),
            )?),
            "stripUnsupportedModalitiesEdits" => Got::V(strip_unsupported_modalities_edits(
                &req(args, 0),
                &str_arg(args, 1)?,
                &req(args, 2),
            )?),
            "stripUnsupportedParams" => Got::V(strip_unsupported_params(
                &req(args, 0),
                &req(args, 1),
                &req(args, 2),
            )?),
            "stripUnsupportedParamsEdits" => Got::V(strip_unsupported_params_edits(
                &req(args, 0),
                &req(args, 1),
                &req(args, 2),
                &req(args, 3),
            )?),
            "applyThinking" | "applyThinkingEdits" => {
                let tf = str_arg(args, 0)?;
                let model = str_arg(args, 1)?;
                let body = req(args, 2);
                let provider = optv(args, 3);
                let intent = optv(args, 4);
                let deps = req(args, 5);
                let out = if fname == "applyThinking" {
                    apply_thinking(&tf, &model, &body, provider, intent, &deps)?
                } else {
                    apply_thinking_edits(&tf, &model, &body, provider, intent, &deps)?
                };
                Got::V(out)
            }
            _ => return Err(Out::Skip),
        })
    })();

    match res {
        Err(Out::Skip) => Out::Skip,
        Err(Out::PortErr(e)) => Out::PortErr(e),
        Err(other) => other,
        Ok(g) => got_cmp(g, exp),
    }
}

#[test]
fn recorded_cases_match() {
    let mut total = 0usize;
    let mut ran = 0usize;
    let mut skipped = 0usize;
    let mut mismatches: Vec<String> = Vec::new();

    for line in CASES.lines() {
        if line.trim().is_empty() {
            continue;
        }
        total += 1;
        let case: Value = serde_json::from_str(line).expect("cases.jsonl is valid JSON");
        let fname = case.get("fn").and_then(Value::as_str).unwrap_or("");
        let args: Vec<Value> = case
            .get("args")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let expected_err = case.get("error").and_then(Value::as_str);
        let expected = case.get("ok");

        let out = run(fname, &args, expected);

        match (expected_err, out) {
            (Some(want_err), Out::PortErr(got_err)) => {
                ran += 1;
                let got_norm = got_err
                    .strip_prefix("TypeError: ")
                    .unwrap_or(&got_err);
                if got_norm != want_err && got_err != want_err {
                    mismatches.push(format!(
                        "{fname} args={args:?}: error expected {want_err:?}, got {got_err:?}"
                    ));
                }
            }
            (Some(_), Out::Skip) => skipped += 1,
            (Some(want_err), other) => {
                ran += 1;
                mismatches.push(format!(
                    "{fname} args={args:?}: error expected {want_err:?}, got {other:?}"
                ));
            }
            (None, Out::Skip) => skipped += 1,
            (None, Out::Match) => ran += 1,
            (None, Out::Mismatch(m)) => {
                ran += 1;
                mismatches.push(format!("{fname} args={args:?}: {m}"));
            }
            (None, Out::PortErr(e)) => {
                ran += 1;
                mismatches.push(format!(
                    "{fname} args={args:?}: unexpected error {e:?}"
                ));
            }
        }
    }

    eprintln!(
        "recorded: total={total} ran={ran} skipped={skipped} mismatches={}",
        mismatches.len()
    );
    assert!(
        mismatches.is_empty(),
        "{} mismatches:\n{}",
        mismatches.len(),
        mismatches[..mismatches.len().min(20)].join("\n")
    );
    assert!(ran > 0, "no cases replayed");
}
