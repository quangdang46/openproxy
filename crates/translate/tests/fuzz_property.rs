//! Deterministic fuzz/property spot checks (round 20): translator
//! entry points and shared concerns over random/malformed JSON,
//! including the `$date` wire marker with out-of-range fields.
//! Seeded xorshift — no new dev-dependencies.

use serde_json::{Value, json};

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn pick<'a, T>(&mut self, xs: &'a [T]) -> &'a T {
        &xs[self.below(xs.len())]
    }
}

const STRINGS: &[&str] = &[
    "",
    "user",
    "assistant",
    "system",
    "tool",
    "hello é🎉",
    "gpt-5",
    "claude-sonnet-4-5",
    "gemini-2.5-pro",
    "data:image/png;base64,iVBORw0KGgo=",
    "data:;base64,%%%",
    "https://example.com/x.png",
    "{\"nested\":true}",
    "2026-12-12T03:00:00.000Z",
    "\u{0}\u{1}control",
];

fn random_json(rng: &mut Rng, depth: usize) -> Value {
    match rng.below(if depth == 0 { 7 } else { 11 }) {
        0 => Value::Null,
        1 => json!(rng.below(2) == 0),
        2 => json!(rng.next() as i64),
        3 => json!(*rng.pick(&[0.0, -1.5, 1e308, 1e-308, 9007199254740993.0])),
        4 => json!(*rng.pick(STRINGS)),
        // Wire markers, incl. malformed $date payloads.
        5 => json!({"$date": rng.pick(&[
            "2026-12-12T03:00:00.000Z",
            "2026-13-01T00:00:00.000Z",
            "2026-00-00T00:00:00.000Z",
            "2026-12-32T99:99:99.999Z",
            "éééééééééééé",
            "Invalid",
            "",
        ])}),
        6 => json!({"$undefined": true}),
        7 | 8 => Value::Array(
            (0..rng.below(5))
                .map(|_| random_json(rng, depth - 1))
                .collect(),
        ),
        _ => {
            let keys = [
                "role",
                "content",
                "messages",
                "model",
                "tools",
                "tool_calls",
                "type",
                "text",
                "name",
                "input",
                "system",
                "temperature",
                "max_tokens",
                "stream",
                "parts",
                "function",
                "arguments",
                "id",
                "image_url",
                "url",
            ];
            let mut map = serde_json::Map::new();
            for _ in 0..rng.below(6) {
                map.insert(rng.pick(&keys).to_string(), random_json(rng, depth - 1));
            }
            Value::Object(map)
        }
    }
}

fn random_body(rng: &mut Rng) -> Value {
    // Half structured chat-shaped, half fully random: the structured
    // half reaches deep translator walks, the random half hits the
    // type-coercion edges.
    if rng.below(2) == 0 {
        let messages: Vec<Value> = (0..rng.below(4))
            .map(|_| {
                json!({
                    "role": rng.pick(&["user", "assistant", "system", "tool", ""]),
                    "content": random_json(rng, 2),
                    "tool_calls": random_json(rng, 1),
                    "name": random_json(rng, 0),
                })
            })
            .collect();
        json!({
            "model": random_json(rng, 0),
            "messages": messages,
            "tools": random_json(rng, 2),
            "temperature": random_json(rng, 0),
            "max_tokens": random_json(rng, 0),
            "system": random_json(rng, 1),
            "input": random_json(rng, 2),
        })
    } else {
        random_json(rng, 4)
    }
}

#[test]
fn translators_random_bodies_never_panic() {
    use openproxy_translate::claude::claude_to_openai_request::claude_to_open_ai_request;
    use openproxy_translate::gemini::openai_to_gemini_request::openai_to_gemini_request;
    use openproxy_translate::openai::openai_to_claude_request::openai_to_claude_request;
    use openproxy_translate::responses::openai_responses_request::openai_responses_to_open_ai_request;

    let mut rng = Rng(0x5eed_1001);
    for i in 0..800 {
        let body = random_body(&mut rng);
        let model = random_json(&mut rng, 1);
        let stream = random_json(&mut rng, 0);
        // Ok or Err are both acceptable; a panic is the finding.
        let _ = openai_to_claude_request(&model, &body, &stream, &json!({}));
        let _ = claude_to_open_ai_request(&model, &body, &stream, &json!({}), &json!({}));
        let _ = openai_to_gemini_request(&model, &body, &stream, &json!({}), &json!({}));
        let _ = openai_responses_to_open_ai_request(&model, &body, &stream, &json!({}), &json!({}));
        let _ = i;
    }
}

#[test]
fn translator_date_marker_out_of_range_never_panics() {
    use openproxy_translate::openai::openai_to_claude_request::openai_to_claude_request;
    // $date values whose month/day are out of range (or whose bytes
    // split a UTF-8 boundary at a fixed slice offset) used to panic
    // in the V8 Date.toString renderer copied into every translator:
    // month 13 indexed past the month-name table, month/day 0
    // underflowed, multibyte input split a char boundary.
    for date in [
        "2026-13-01T00:00:00.000Z",
        "2026-00-10T00:00:00.000Z",
        "2026-12-00T00:00:00.000Z",
        "2026-99-99T99:99:99.999Z",
        "aééééééééééééééé",
        "2026-12-12T03:00:00.000Z",
    ] {
        let body = json!({
            "model": "m",
            "messages": [{"role": "user", "content": [{"type": "text", "text": {"$date": date}}]}],
            "system": {"$date": date},
        });
        let model = json!({"$date": date});
        let _ = openai_to_claude_request(&model, &body, &json!(false), &json!({}));
        let _ = openai_to_claude_request(&json!("m"), &body, &json!(false), &json!({}));
    }
}

#[test]
fn deep_nested_json_strings_never_overflow() {
    // A depth-capped request body can still carry a *string* field
    // (tool-call arguments) that is itself 100k-deep JSON. The
    // JSON.parse emulations must error/fall back like V8's
    // RangeError, not recurse in serde_json (unbounded_depth).
    use openproxy_translate::openai::openai_to_claude_request::openai_to_claude_request;
    use openproxy_translate::shared::concerns;
    let deep = format!("{}{}", "[".repeat(100_000), "]".repeat(100_000));
    assert_eq!(
        concerns::safe_parse_json(&deep, &json!({"fallback": true})).unwrap(),
        json!({"fallback": true})
    );
    let body = json!({
        "model": "m",
        "messages": [{
            "role": "assistant",
            "content": null,
            "tool_calls": [{
                "id": "call_1", "type": "function",
                "function": {"name": "f", "arguments": deep},
            }],
        }],
    });
    let _ = openai_to_claude_request(&json!("m"), &body, &json!(false), &json!({}));
}

#[test]
fn shared_concerns_random_inputs_never_panic() {
    use openproxy_translate::shared::concerns;
    let mut rng = Rng(0x5eed_1002);
    for _ in 0..2000 {
        let v = random_json(&mut rng, 3);
        let s = rng.pick(STRINGS);
        let _ = concerns::parse_data_uri(s);
        let _ = concerns::safe_parse_json(s, &v);
        let _ = concerns::strip_thinking_suffix(s);
        let _ = concerns::parse_suffix(s);
        let _ = concerns::extract_thinking(&v);
        let _ = concerns::capture_thinking(&v);
        let _ = concerns::ensure_tool_call_ids(&v);
        let _ = concerns::fix_missing_tool_responses(&v);
        let _ = concerns::strip_unsupported_params(&v, &v, &v);
        let _ = concerns::apply_thinking("claude", "m", &v, None, None, &v);
        let _ = concerns::build_usage(&v);
        let _ = concerns::collapse_text_parts(&v, None);
    }
    // Oversized string fields stay linear.
    let big = "x".repeat(2_000_000);
    let body = json!({"messages": [{"role": "user", "content": big}]});
    let _ = openproxy_translate::openai::openai_to_claude_request::openai_to_claude_request(
        &json!("m"),
        &body,
        &json!(false),
        &json!({}),
    );
    assert!(
        concerns::parse_data_uri(&format!("data:text/plain;base64,{}", "A".repeat(1_000_000)))
            .is_ok()
    );
}
