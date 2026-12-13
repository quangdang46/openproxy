//! Direct coverage for `crate::claude::claude_format` helpers:
//! `ensureTrailingUserTurn`, `anchorClaudeCache` (cap + defer_loading),
//! `hasValidContent`.

use serde_json::{Value, json};

use openproxy_translate::claude::claude_format::{
    anchor_claude_cache, ensure_trailing_user_turn, has_valid_content,
};

fn user_text(text: &str) -> Value {
    json!({"role": "user", "content": text})
}

fn assistant_text(text: &str) -> Value {
    json!({"role": "assistant", "content": text})
}

const CACHE: &str = r#"{"type":"ephemeral"}"#;

fn cache_count(body: &Value) -> usize {
    let cc = |v: &Value| {
        v.get("cache_control")
            .is_some_and(|c| !c.is_null() && c != &Value::Bool(false))
    };
    let mut n = 0;
    if let Some(sys) = body.get("system").and_then(Value::as_array) {
        n += sys.iter().filter(|b| cc(b)).count();
    }
    if let Some(tools) = body.get("tools").and_then(Value::as_array) {
        n += tools.iter().filter(|b| cc(b)).count();
    }
    if let Some(msgs) = body.get("messages").and_then(Value::as_array) {
        for m in msgs {
            match m.get("content") {
                Some(Value::Array(blocks)) => n += blocks.iter().filter(|b| cc(b)).count(),
                Some(c) if cc(c) => n += 1,
                _ => {}
            }
        }
    }
    n
}

// ── ensureTrailingUserTurn (claude.js:355) ────────────────────────────────────

#[test]
fn trailing_appends_continue_after_assistant_tail() {
    let msgs = json!([user_text("hi"), assistant_text("yo")]);
    let out = ensure_trailing_user_turn(msgs.clone(), json!("user")).unwrap();
    assert_eq!(out.as_array().unwrap().len(), 3);
    assert_eq!(out[2]["role"], json!("user"));
    assert_eq!(
        out[2]["content"],
        json!([{"type": "text", "text": "Continue."}])
    );
    // Original messages untouched (clone semantics over the wire).
    assert_eq!(msgs.as_array().unwrap().len(), 2);
}

#[test]
fn trailing_passthrough_when_original_was_assistant() {
    let msgs = json!([user_text("hi"), assistant_text("yo")]);
    let out = ensure_trailing_user_turn(msgs.clone(), json!("assistant")).unwrap();
    assert_eq!(out, msgs);
}

#[test]
fn trailing_passthrough_when_tail_not_assistant() {
    let msgs = json!([assistant_text("yo"), user_text("hi")]);
    let out = ensure_trailing_user_turn(msgs.clone(), json!("user")).unwrap();
    assert_eq!(out, msgs);
}

#[test]
fn trailing_passthrough_non_array_and_empty() {
    let obj = json!({"role": "assistant"});
    assert_eq!(
        ensure_trailing_user_turn(obj.clone(), json!("user")).unwrap(),
        obj
    );
    // Empty array: last?.role is undefined → !== "assistant" → unchanged.
    assert_eq!(
        ensure_trailing_user_turn(json!([]), json!("user")).unwrap(),
        json!([])
    );
    // Null originalLastRole is not "assistant" → append still happens.
    let out = ensure_trailing_user_turn(json!([assistant_text("x")]), Value::Null).unwrap();
    assert_eq!(out.as_array().unwrap().len(), 2);
}

// ── anchorClaudeCache cap (claude.js:91-111, 395) ─────────────────────────────

#[test]
fn anchor_caps_cache_blocks_at_four() {
    // 6 pre-marked message blocks. anchorClaudeCache strips message-block
    // cache_control before counting (tail pass), so the >=4 cap branch is
    // reached only via system/tools markers: last system block + last
    // cacheable tool are re-anchored (2), plus 3 extra tools pre-marked and
    // stripped by the head pass → count is 2 < 4, so no cap-overflow case
    // here; instead assert the head anchors land and extras are stripped.
    let body = json!({
        "system": [
            {"type": "text", "text": "s1", "cache_control": {"type": "ephemeral"}},
            {"type": "text", "text": "s2", "cache_control": {"type": "ephemeral"}}
        ],
        "tools": [
            {"name": "a", "cache_control": {"type": "ephemeral"}},
            {"name": "b", "cache_control": {"type": "ephemeral"}},
            {"name": "c", "defer_loading": true, "cache_control": {"type": "ephemeral"}}
        ],
        "messages": [
            {"role": "user", "content": [
                {"type": "text", "text": "u1", "cache_control": {"type": "ephemeral"}},
                {"type": "text", "text": "u2", "cache_control": {"type": "ephemeral"}}
            ]},
            {"role": "assistant", "content": [
                {"type": "text", "text": "a1", "cache_control": {"type": "ephemeral"}},
                {"type": "text", "text": "a2", "cache_control": {"type": "ephemeral"}}
            ]},
            {"role": "user", "content": [
                {"type": "text", "text": "u3", "cache_control": {"type": "ephemeral"}},
                {"type": "text", "text": "u4", "cache_control": {"type": "ephemeral"}}
            ]}
        ]
    });
    let out = anchor_claude_cache(body).unwrap();
    assert!(
        cache_count(&out) <= 4,
        "expected <=4 cache_control markers, got {}: {out}",
        cache_count(&out)
    );
    // defer_loading tool never carries cache_control.
    assert!(out["tools"][2].get("cache_control").is_none(), "{out}");
    // Head anchor: last system block → 1h ephemeral; earlier system stripped.
    assert_eq!(
        out["system"][1]["cache_control"],
        json!({"type": "ephemeral", "ttl": "1h"})
    );
    assert!(out["system"][0].get("cache_control").is_none(), "{out}");
    // Last cacheable tool (b) → 1h; tool a stripped.
    assert_eq!(
        out["tools"][1]["cache_control"],
        json!({"type": "ephemeral", "ttl": "1h"})
    );
    assert!(out["tools"][0].get("cache_control").is_none(), "{out}");
    let _ = CACHE;
}

#[test]
fn anchor_cap_branch_trims_to_four() {
    // Force the >=4 branch: system array + tools yield 2 head anchors, and
    // message blocks are stripped in the tail pass BEFORE the count check?
    // Source order (claude_format.rs:1318): count check runs after head
    // anchors but before the message tail pass, and countCacheControlBlocks
    // counts message blocks too — so pre-marked message blocks push the
    // count >= 4 and capCacheControlBlocks trims non-head markers first.
    let msg = |i: usize| {
        json!({"role": "user", "content": [
            {"type": "text", "text": format!("m{i}a"), "cache_control": {"type": "ephemeral"}},
            {"type": "text", "text": format!("m{i}b"), "cache_control": {"type": "ephemeral"}}
        ]})
    };
    let body = json!({
        "system": [{"type": "text", "text": "s", "cache_control": {"type": "ephemeral"}}],
        "tools": [
            {"name": "a", "cache_control": {"type": "ephemeral"}},
            {"name": "d", "defer_loading": true, "cache_control": {"type": "ephemeral"}}
        ],
        "messages": [msg(0), msg(1), msg(2)]
    });
    assert_eq!(cache_count(&body), 9); // 1 sys + 2 tools + 6 blocks; capped below
    let out = anchor_claude_cache(body).unwrap();
    assert_eq!(cache_count(&out), 4, "cap trims to exactly 4: {out}");
    // defer_loading tool stripped even on the cap path (line 1266 runs first).
    assert!(out["tools"][1].get("cache_control").is_none(), "{out}");
    // Head anchors survive the cap.
    assert_eq!(
        out["system"][0]["cache_control"],
        json!({"type": "ephemeral", "ttl": "1h"})
    );
    assert_eq!(
        out["tools"][0]["cache_control"],
        json!({"type": "ephemeral", "ttl": "1h"})
    );
}

// ── hasValidContent (claude.js:48) ────────────────────────────────────────────

#[test]
fn valid_content_table() {
    let cases: Vec<(Value, bool)> = vec![
        (json!({"content": "hello"}), true),
        (json!({"content": "  spaced  "}), true),
        (json!({"content": "   "}), false),
        (json!({"content": ""}), false),
        (json!({}), false),
        (json!({"content": null}), false),
        (json!({"content": 42}), false),
        (json!({"content": true}), false),
        (json!({"content": {"type": "text", "text": "x"}}), true),
        (json!({"content": {"type": "text", "text": " "}}), false),
        (json!({"content": {"type": "image", "source": {}}}), true),
        (
            json!({"content": {"type": "thinking", "thinking": "x"}}),
            false,
        ),
        (json!({"content": []}), false),
        (
            json!({"content": [{"type": "text", "text": " "}, {"type": "tool_use", "id": "t"}]}),
            true,
        ),
        (json!({"content": [{"type": "text", "text": " "}]}), false),
        (json!({"content": [null, {"type": "document"}]}), true),
        (json!({"content": [{"type": "container_upload"}]}), true),
    ];
    for (msg, want) in &cases {
        let got = has_valid_content(msg.clone()).unwrap();
        assert_eq!(got, json!(want), "msg={msg}");
    }
}
