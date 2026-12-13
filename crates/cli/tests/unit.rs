//! Merged unit tests, adapted from the eight source crates' `tests/unit.rs`
//! (assertions verbatim; only the crate path changed to `openproxy_cli::<module>`).

use openproxy_cli::api::{
    CLI_TOKEN_HEADER, REQUEST_TIMEOUT_MS, configure, default_config, has_body, is_https,
    network_error_body, parse_error_body, request_options, shape_response, timeout_body,
    token_input,
};
use openproxy_cli::connect::{
    CLAUDE_MODELS, TOOL_IDS, ToolInfo, resolve_tools, strip_trailing_commas, tool_infos,
};
use openproxy_cli::hooks::summarize_npm_error;
use openproxy_cli::menus::{
    PROVIDER_MODELS, build_provider_header, count_connections_by_provider, display_api_keys_box,
    format_combo_label, format_model, get_auth_type, provider_alias,
};
use openproxy_cli::show::{
    has_error, inspect_record, mask_key as show_mask_key, parse_args, print_record,
};
use openproxy_cli::terminal::{placeholder_header, render_header};
use openproxy_cli::utils::{
    combo_model_id, exclude_combos_flag, format_bytes_typed, format_date_typed,
    format_number_typed, get_relative_time_typed, group_available_models, mask_key,
    normalize_exe_name, parse_confirm_answer, parse_pid_record, parse_select_answer,
    process_matches_exe_pure, prompt_answer, shape_endpoint, shape_endpoint_colored,
    sort_provider_keys, truncate,
};
use openproxy_cli::xai_video::sanitize_text;
use serde_json::json;

// ---- cli-api ----
#[test]
fn config_and_token() {
    assert_eq!(CLI_TOKEN_HEADER, "x-9r-cli-token");
    assert_eq!(REQUEST_TIMEOUT_MS, 30_000);
    assert_eq!(
        default_config(),
        json!({"host": "localhost", "port": 20128, "protocol": "http:"})
    );
    assert_eq!(
        configure(&default_config(), &json!({"port": 9999, "extra": 1})),
        json!({"host": "localhost", "port": 9999, "protocol": "http:", "extra": 1})
    );
    assert_eq!(token_input("mid", "sec"), "mid9r-cli-authsec");
    assert!(is_https("https:") && !is_https("http:"));
}

#[test]
fn request_shaping() {
    assert!(has_body("POST", Some(&json!({"a": 1}))));
    assert!(!has_body("GET", Some(&json!({"a": 1}))));
    assert!(!has_body("POST", None));
    assert!(!has_body("POST", Some(&json!(""))));
    let o = request_options(&default_config(), "GET", "/api/providers", "tok");
    assert_eq!(o["hostname"], "localhost");
    assert_eq!(o["headers"]["x-9r-cli-token"], "tok");
    assert_eq!(o["headers"]["Content-Type"], "application/json");
}

#[test]
fn response_shaping() {
    assert_eq!(
        shape_response(200, &json!({"ok": 1})),
        json!({"success": true, "data": {"ok": 1}, "statusCode": 200})
    );
    assert_eq!(
        shape_response(500, &json!({})),
        json!({"success": false, "error": "HTTP 500", "statusCode": 500})
    );
    assert_eq!(
        shape_response(200, &json!({"error": "bad"})),
        json!({"success": false, "error": "bad", "statusCode": 200})
    );
    // JS `||`: empty-string error falls back to HTTP text
    assert_eq!(
        shape_response(404, &json!({"error": ""}))["error"],
        "HTTP 404"
    );
    assert_eq!(
        parse_error_body("Unexpected token"),
        json!({"success": false, "error": "Failed to parse response: Unexpected token"})
    );
    assert_eq!(
        network_error_body("ECONNREFUSED"),
        json!({"success": false, "error": "Network error: ECONNREFUSED"})
    );
    assert_eq!(
        timeout_body(),
        json!({"success": false, "error": "Request timeout"})
    );
}

// ---- cli-cmd-connectTools ----
fn ids(tools: &[ToolInfo]) -> Vec<&'static str> {
    tools.iter().map(|t| t.id).collect()
}

#[test]
fn resolves_all_tools_in_declaration_order() {
    let tools = resolve_tools(&json!(["all"])).unwrap();
    assert_eq!(ids(&tools), TOOL_IDS.to_vec());
    assert_eq!(tools.len(), 9);
    // Spot-check projections.
    let omp = tools.iter().find(|t| t.id == "omp").unwrap();
    assert_eq!(omp.needs_model, Some(false));
    assert_eq!(omp.route, None);
    let codex = tools.iter().find(|t| t.id == "codex").unwrap();
    assert_eq!(codex.route, Some("codex-settings"));
    assert_eq!(codex.name, "OpenAI Codex CLI");
}

#[test]
fn string_list_iterates_code_points() {
    // A string iterates as code points: "" yields nothing; any non-empty
    // string hits unknown single-char tool ids.
    assert_eq!(resolve_tools(&json!("")).unwrap(), vec![]);
    let err = resolve_tools(&json!("p")).unwrap_err();
    assert!(err.starts_with("Unknown tool \"p\""), "{err}");
    // Multi-char strings fail on the FIRST char.
    let err = resolve_tools(&json!("pi")).unwrap_err();
    assert!(err.starts_with("Unknown tool \"p\""), "{err}");
}

#[test]
fn coercion_trim_case_and_aliases() {
    // String()/trim()/toLowerCase() per element.
    let tools = resolve_tools(&json!(["  CLAUDE  ", "claude-code", "KILO"])).unwrap();
    assert_eq!(ids(&tools), vec!["claude", "kilo"]);
    // Output order is TOOLS declaration order: droid, kilo, pi, omp.
    assert_eq!(
        ids(&resolve_tools(&json!([
            "factory",
            "kilocode",
            "oh-my-pi",
            "pi-coding-agent"
        ]))
        .unwrap()),
        vec!["droid", "kilo", "pi", "omp"]
    );
    let tools = resolve_tools(&json!([
        "factory",
        "kilocode",
        "oh-my-pi",
        "pi-coding-agent"
    ]))
    .unwrap();
    assert_eq!(tools[2].id, "pi");
    assert_eq!(tools[2].route, Some("pi-settings"));
    assert_eq!(tools[3].id, "omp");
    assert_eq!(tools[3].needs_model, Some(false));
}

#[test]
fn non_string_elements_coerce() {
    // numbers/bools/null/objects all String()-coerce; none are tools.
    let err = resolve_tools(&json!([1])).unwrap_err();
    assert_eq!(
        err,
        "Unknown tool \"1\". Supported: claude, codex, opencode, droid, crush, kilo, cline, pi, omp, all"
    );
    let err = resolve_tools(&json!([true])).unwrap_err();
    assert!(err.starts_with("Unknown tool \"true\""), "{err}");
    let err = resolve_tools(&json!([null])).unwrap_err();
    assert!(err.starts_with("Unknown tool \"null\""), "{err}");
    let err = resolve_tools(&json!([{}])).unwrap_err();
    assert!(err.starts_with("Unknown tool \"[object Object]\""), "{err}");
    // arrays inside the list join with commas.
    let err = resolve_tools(&json!([["a", "b"]])).unwrap_err();
    assert!(err.starts_with("Unknown tool \"a,b\""), "{err}");
    // [null] inside → "" → skipped as empty.
    assert_eq!(resolve_tools(&json!([[null]])).unwrap(), vec![]);
}

#[test]
fn empty_and_dedupe() {
    assert_eq!(resolve_tools(&json!([])).unwrap(), vec![]);
    assert_eq!(resolve_tools(&json!(["", "   "])).unwrap(), vec![]);
    // duplicates collapse; "all" dedupes against explicit ids.
    let tools = resolve_tools(&json!(["pi", "pi", "all", "PI"])).unwrap();
    assert_eq!(ids(&tools), TOOL_IDS.to_vec());
}

#[test]
fn non_iterable_inputs_error() {
    for v in [json!(0), json!(null), json!(true), json!({}), json!(1.5)] {
        assert_eq!(
            resolve_tools(&v).unwrap_err(),
            "list is not iterable",
            "{v}"
        );
    }
}

#[test]
fn tool_metadata() {
    assert_eq!(tool_infos().len(), 9);
    assert_eq!(CLAUDE_MODELS.len(), 4);
    assert_eq!(CLAUDE_MODELS[0].flag, "fable");
    assert_eq!(CLAUDE_MODELS[3].env_key, "ANTHROPIC_DEFAULT_HAIKU_MODEL");
}

#[test]
fn strips_trailing_commas() {
    assert_eq!(strip_trailing_commas("{\"a\":1,}"), "{\"a\":1}");
    assert_eq!(strip_trailing_commas("[1,2, ]"), "[1,2 ]");
    assert_eq!(strip_trailing_commas("{\"a\":\"x,}\"}"), "{\"a\":\"x,}\"}");
    assert_eq!(
        strip_trailing_commas("{\"a\":\"\\\"}\",}"),
        "{\"a\":\"\\\"}\"}"
    );
    assert_eq!(strip_trailing_commas("plain"), "plain");
    // ",}" is a trailing-comma match → the comma is dropped.
    assert_eq!(strip_trailing_commas("{,}"), "{}");
    // A comma NOT before }/] survives.
    assert_eq!(
        strip_trailing_commas("{\"a\":1,\"b\":2}"),
        "{\"a\":1,\"b\":2}"
    );
    // JS \s Unicode spaces before }/] (U+00A0, U+3000, U+FEFF).
    assert_eq!(
        strip_trailing_commas("{\"a\":1,\u{00a0}}"),
        "{\"a\":1\u{00a0}}"
    );
    assert_eq!(
        strip_trailing_commas("[1,\u{3000}\u{feff}]"),
        "[1\u{3000}\u{feff}]"
    );
}

// ---- cli-cmd-show ----
fn argv(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

#[test]
fn mask() {
    assert_eq!(show_mask_key(""), "****");
    assert_eq!(show_mask_key("short"), "****");
    assert_eq!(show_mask_key("sk-1234567890abcd"), "sk-123\u{2026}abcd");
}

#[test]
fn parse() {
    let o = parse_args(&argv(&["claude", "--json"])).unwrap();
    assert_eq!(o.tools, ["claude"]);
    assert!(o.json);
    let o = parse_args(&argv(&["--tools", "claude,codex", "-h"])).unwrap();
    assert_eq!(o.tools, ["claude", "codex"]);
    assert!(o.help);
    assert_eq!(
        parse_args(&argv(&["--tools"])).unwrap_err(),
        "Missing value for --tools"
    );
    assert_eq!(
        parse_args(&argv(&["--bogus"])).unwrap_err(),
        "Unknown option: --bogus"
    );
    assert!(parse_args(&argv(&[])).unwrap().tools.is_empty());
}

#[test]
fn inspect_and_print() {
    let ok = inspect_record(
        "claude",
        "Claude Code",
        &["/p/settings.json".into()],
        &Ok(
            json!({"baseUrl": "http://x:20128", "apiKey": "sk-1234567890abcd", "models": {"opus": "m1"}}),
        ),
    );
    assert_eq!(ok["configured"], json!(true));
    assert_eq!(ok["apiKey"], json!("sk-123\u{2026}abcd"));
    let lines = print_record(&ok);
    assert!(lines[0].starts_with("\u{2705} Claude Code"));
    assert!(lines.iter().any(|l| l.contains("opus")));
    let err = inspect_record("codex", "Codex", &["/p".into()], &Err("read fail".into()));
    assert_eq!(print_record(&err), vec!["\u{274c} Codex: read fail"]);
    assert!(has_error(&[ok.clone(), err]));
    let none = inspect_record("pi", "Pi", &["/p/pi.json".into()], &Ok(json!({})));
    assert_eq!(
        print_record(&none),
        vec!["\u{2022} Pi: not configured for OpenProxy (/p/pi.json)"]
    );
}

// ---- cli-menus ----
#[test]
fn auth_and_counts() {
    assert_eq!(get_auth_type("claude"), "oauth");
    assert_eq!(get_auth_type("openai"), "apikey");
    assert_eq!(get_auth_type("nope"), "apikey");
    assert_eq!(provider_alias("claude"), "cc");
    assert_eq!(provider_alias("openai"), "openai");
    assert_eq!(provider_alias("nope"), "nope");
    let c = count_connections_by_provider(&[
        json!({"provider": "claude"}),
        json!({"providerId": "codex"}),
        json!({"provider": "", "providerId": "codex"}),
        json!({}),
    ]);
    assert_eq!(c["claude"], 1);
    assert_eq!(c["codex"], 2);
    assert_eq!(c["undefined"], 1);
}

#[test]
fn header_and_tables() {
    assert_eq!(
        PROVIDER_MODELS
            .iter()
            .find(|(a, _)| *a == "cc")
            .unwrap()
            .1
            .len(),
        3
    );
    let h = build_provider_header("claude");
    assert!(h.contains("Alias:"), "{h}");
    assert!(h.contains("cc/claude-opus-4-5-20251101"), "{h}");
    assert!(!h.contains("more)"));
    let h2 = build_provider_header("openai");
    assert!(!h2.contains("(+0 more)"));
    let h3 = build_provider_header("unknown-x");
    assert!(h3.contains("No models configured"), "{h3}");
}

#[test]
fn model_and_label() {
    assert_eq!(format_model(&json!("m")), "m");
    assert_eq!(format_model(&json!({"id": "x"})), "x");
    assert_eq!(format_model(&json!({"name": "n"})), "n");
    assert_eq!(
        format_model(&json!({"provider": "p", "model": "mm"})),
        "p/mm"
    );
    assert_eq!(format_model(&json!(42)), "42");
    assert_eq!(
        format_combo_label(&json!({"name": "c1", "models": ["a", {"id": "b"}]})),
        "c1: a \u{2192} b"
    );
    let long = format_combo_label(&json!({"name": "c", "models": ["x".repeat(50)]}));
    assert!(
        long.ends_with("...") && long.chars().count() <= 44,
        "{long}"
    );
}

#[test]
fn keys_box() {
    let empty = display_api_keys_box(&[]);
    assert!(
        empty.iter().any(|l| l.contains("No API keys found")),
        "{empty:?}"
    );
    let one = display_api_keys_box(&[
        json!({"name": "main", "masked_key": "sk-****", "created": "2026-01-01", "last_used": null}),
    ]);
    assert!(
        one.iter().any(|l| l.contains("Your API Keys (1):")),
        "{one:?}"
    );
    assert!(one.iter().any(|l| l.contains("Last used: Never")));
    assert!(one.iter().any(|l| l.contains("Create New API Key")));
}

// ---- cli-terminal-ui ----
#[test]
fn header_off_and_placeholder() {
    let h = render_header(20128, &json!([]), &json!({}));
    assert!(h.contains("Endpoint: http://localhost:20128/v1"), "{h}");
    assert!(h.contains("No API keys yet"));
    assert_eq!(placeholder_header(20128).lines().count(), 3);
    assert!(placeholder_header(1).contains("http://localhost:1/v1"));
}

#[test]
fn header_on_with_keys() {
    let h = render_header(
        20128,
        &json!([{"key": "sk-a"}, {"key": "sk-b"}]),
        &json!({"enabled": true, "publicUrl": "https://t.example", "shortId": "ab12"}),
    );
    assert!(h.contains("https://t.example/v1"), "{h}");
    assert!(h.contains("ON"));
    assert!(h.contains("(ab12)"));
    assert!(h.contains("sk-a") && h.contains("sk-b"));
    // strict === true: enabled truthy-non-bool stays OFF
    let h2 = render_header(
        20128,
        &json!([]),
        &json!({"enabled": 1, "publicUrl": "https://t.example"}),
    );
    assert!(h2.contains("OFF"));
}

// ---- cli-utils ----
#[test]
fn combo_model_id_number_is_null() {
    // Corpus row: comboModelId(0) -> null
    assert_eq!(combo_model_id(&json!(0)).unwrap(), serde_json::Value::Null);
}

#[test]
fn truncate_short_and_infinite() {
    // Corpus rows: truncate("abc", -Infinity encoded) -> "..."
    let out = truncate("abc".into(), f64::NEG_INFINITY).unwrap();
    assert!(out.ends_with("..."), "out={out}");
}

#[test]
fn mask_key_short_is_stars() {
    // Corpus row: maskKey("strasse" with ß) -> "***" (short key)
    let units = mask_key("straße".into()).unwrap();
    assert_eq!(String::from_utf16_lossy(&units), "***");
}

#[test]
fn invalid_dates_and_number_formats() {
    // Corpus rows: formatDate("Hello World") -> "Invalid Date";
    // formatNumber(Infinity) -> "∞"; formatBytes(-1) -> "0 B";
    // getRelativeTime("straße") -> "Invalid Date"
    assert_eq!(
        format_date_typed(&json!("Hello World")).unwrap(),
        "Invalid Date"
    );
    assert_eq!(format_number_typed(f64::INFINITY).unwrap(), "∞");
    assert_eq!(format_bytes_typed(-1.0).unwrap(), "0 B");
    assert_eq!(
        get_relative_time_typed(&json!("straße")).unwrap(),
        "Invalid Date"
    );
}

#[test]
fn endpoint_shaping_strict_enabled() {
    // endpoint.js:16-20: enabled === true strict; success truthiness;
    // publicUrl truthiness gates the tunnel URL.
    let ok = shape_endpoint(
        &json!({"success": true, "data": {"enabled": true, "publicUrl": "https://t.example"}}),
        20128.0,
    );
    assert_eq!(
        ok,
        json!({"endpoint": "https://t.example/v1", "tunnelEnabled": true})
    );
    assert_eq!(
        shape_endpoint_colored(&ok),
        "\x1b[32mhttps://t.example/v1\x1b[0m"
    );
    // enabled: 1 is truthy but !== true -> localhost
    let strict = shape_endpoint(
        &json!({"success": true, "data": {"enabled": 1, "publicUrl": "https://t.example"}}),
        20128.0,
    );
    assert_eq!(strict["endpoint"], "http://localhost:20128/v1");
    assert_eq!(strict["tunnelEnabled"], false);
    // failed fetch -> publicUrl "" branch, localhost
    let failed = shape_endpoint(
        &json!({"success": false, "data": {"enabled": true, "publicUrl": "https://t.example"}}),
        8080.0,
    );
    assert_eq!(failed["endpoint"], "http://localhost:8080/v1");
    // empty publicUrl -> localhost even when enabled
    let empty = shape_endpoint(
        &json!({"success": true, "data": {"enabled": true, "publicUrl": ""}}),
        20128.0,
    );
    assert_eq!(empty["endpoint"], "http://localhost:20128/v1");
}

#[test]
fn pid_record_parse_and_exe_match() {
    // launcherProcess.js:39-55 parse + :22 toPid strict safe-int
    let rec = parse_pid_record(
        r#"{"cliPid": 10, "serverPid": 20, "port": 20128, "exe": "/usr/bin/node"}"#,
    )
    .unwrap();
    assert_eq!(
        rec,
        json!({"cliPid": 10, "serverPid": 20, "port": 20128, "exe": "/usr/bin/node"})
    );
    assert!(parse_pid_record(r#"{"cliPid": "10", "exe": "x"}"#).is_none()); // string pid -> null
    assert!(parse_pid_record(r#"{"cliPid": 0, "exe": "x"}"#).is_none());
    assert!(parse_pid_record(r#"{"cliPid": 10, "exe": ""}"#).is_none());
    assert!(parse_pid_record("not json").is_none());
    assert!(
        parse_pid_record(r#"{"cliPid": 10, "serverPid": -5, "port": "x", "exe": "e"}"#)
            .map(|r| r["serverPid"].is_null() && r["port"].is_null())
            .unwrap_or(false)
    );
    // :76 normalize + :100 match (lookup injected)
    assert_eq!(normalize_exe_name(&json!("Node.EXE")), "node");
    assert_eq!(normalize_exe_name(&json!(0)), "");
    assert!(process_matches_exe_pure(
        &json!(10),
        &json!("node"),
        Ok("/usr/local/bin/node")
    ));
    assert!(!process_matches_exe_pure(
        &json!(10),
        &json!("node"),
        Ok("/usr/local/bin/deno")
    ));
    assert!(!process_matches_exe_pure(
        &json!(10),
        &json!("node"),
        Err(())
    ));
    assert!(!process_matches_exe_pure(
        &json!("10"),
        &json!("node"),
        Ok("/usr/local/bin/node")
    ));
}

#[test]
fn model_grouping_and_input_parsers() {
    // modelSelector.js:66-112 grouping
    let grouped = group_available_models(
        &json!({"success": true, "data": {"data": [
            {"id": "c1", "owned_by": "combo"},
            {"id": "m1", "owned_by": "cc"},
            {"id": "m2", "owned_by": "openai"},
            {"id": "m3", "owned_by": "nobody"},
        ]}}),
        &json!({"success": true, "data": {"connections": [
            {"provider": "claude", "isActive": true},
            {"provider": "openai", "isActive": false},
        ]}}),
    );
    assert_eq!(grouped["combos"], json!(["c1"]));
    assert_eq!(grouped["groups"], json!({"cc": ["m1"]})); // openai inactive, nobody unconnected
    // providerSpecificData.prefix wins over the id->alias map
    let prefixed = group_available_models(
        &json!({"success": true, "data": {"data": [{"id": "m", "owned_by": "zz"}]}}),
        &json!({"success": true, "data": {"connections": [{"provider": "claude", "providerSpecificData": {"prefix": "zz"}}]}}),
    );
    assert_eq!(prefixed["groups"], json!({"zz": ["m"]}));
    // failed models fetch -> empty
    assert_eq!(
        group_available_models(&json!({"success": false}), &json!({})),
        json!({"combos": [], "groups": {}})
    );
    // alias sort: unknown rank 999, stable
    let mut keys = vec!["zz".to_string(), "cx".to_string(), "cc".to_string()];
    sort_provider_keys(&mut keys);
    assert_eq!(keys, vec!["cc", "cx", "zz"]);
    // input.js parsers: parseInt radix 10, confirm lowercase
    assert_eq!(parse_select_answer("2", 3), Some(1));
    assert_eq!(parse_select_answer("2abc", 3), Some(1));
    assert_eq!(parse_select_answer("0", 3), None);
    assert_eq!(parse_select_answer("x", 3), None);
    assert_eq!(parse_confirm_answer("YES"), Some(true)); // prompt trims first; parser lowercases
    assert_eq!(parse_confirm_answer("nope"), None);
    // prompt: (answer || "").trim()
    assert_eq!(prompt_answer(None), "");
    assert_eq!(prompt_answer(Some(&json!(""))), "");
    assert_eq!(prompt_answer(Some(&json!("  hi "))), "hi");
    // destructuring default: undefined -> absent; 0/null stay present
    assert!(exclude_combos_flag(Some(&json!({}))).is_none());
    assert_eq!(
        exclude_combos_flag(Some(&json!({"excludeCombos": 0}))),
        Some(&json!(0))
    );
}

// ---- cli-hooks ----
#[test]
fn none_and_empty_map_to_unknown_error() {
    assert_eq!(summarize_npm_error(None).unwrap(), "Unknown error");
    assert_eq!(summarize_npm_error(Some("")).unwrap(), "Unknown error");
    assert_eq!(
        summarize_npm_error(Some("   \n  ")).unwrap(),
        "Unknown error"
    );
}

#[test]
fn ordered_regex_table_wins() {
    assert_eq!(
        summarize_npm_error(Some("npm ERR! getaddrinfo ENOTFOUND registry")).unwrap(),
        "No internet connection or registry unreachable"
    );
    assert_eq!(
        summarize_npm_error(Some("EACCES: permission denied, open")).unwrap(),
        "Permission denied (check folder permissions)"
    );
    assert_eq!(
        summarize_npm_error(Some("ENOSPC: no space left on device")).unwrap(),
        "Not enough disk space"
    );
    assert_eq!(
        summarize_npm_error(Some("node-gyp ERR! find Python")).unwrap(),
        "Missing build tools (Xcode CLT / Python / VS Build Tools)"
    );
    // "version found" does not match `version…not found` — the npm ERR!
    // capture wins and returns the group text verbatim.
    assert_eq!(
        summarize_npm_error(Some("npm ERR! notarget No matching version found")).unwrap(),
        "notarget No matching version found"
    );
    assert_eq!(
        summarize_npm_error(Some("ETARGET: No matching version found for x")).unwrap(),
        "Package version not found on registry"
    );
}

#[test]
fn fallback_is_last_nonempty_trimmed_line() {
    assert_eq!(
        summarize_npm_error(Some("first line\nsecond line\n")).unwrap(),
        "second line"
    );
    assert_eq!(summarize_npm_error(Some("  padded  ")).unwrap(), "padded");
}

#[test]
fn npm_err_line_is_captured_and_truncated_to_200_utf16_units() {
    // The capture group excludes the "npm ERR! " prefix; the returned
    // summary is the captured text sliced to 200 UTF-16 code units.
    let long = format!("npm ERR! {}", "x".repeat(500));
    let out = summarize_npm_error(Some(&long)).unwrap();
    assert_eq!(out, "x".repeat(200));

    // The ordered table is checked before the `npm ERR!` capture, so an
    // ETARGET-looking npm line still maps to the table summary.
    assert_eq!(
        summarize_npm_error(Some("npm ERR! ETARGET not found")).unwrap(),
        "Package version not found on registry"
    );
}

#[test]
fn npm_err_capture_returns_group_text() {
    let out = summarize_npm_error(Some("npm ERR! some arbitrary failure")).unwrap();
    assert_eq!(out, "some arbitrary failure");
}

// ---- cli-cmd-xaiVideo ----
#[test]
fn plain_text_passthrough() {
    assert_eq!(sanitize_text("hello world"), "hello world");
    assert_eq!(sanitize_text(""), "");
}

#[test]
fn bearer_token_redacted() {
    // 8+ token chars after "Bearer" + whitespace.
    assert_eq!(
        sanitize_text("Authorization: Bearer abcdefgh"),
        "Authorization: Bearer [redacted]"
    );
    // case-insensitive keyword; `=` is a token char so the whole run
    // after the whitespace is consumed.
    assert_eq!(
        sanitize_text("bearer token=XYZ_123+/="),
        "Bearer [redacted]"
    );
    // multiple occurrences; the replacement is always the canonical
    // "Bearer [redacted]" regardless of the matched keyword's case.
    assert_eq!(
        sanitize_text("Bearer aaaaaaaa and BEARER bbbbbbbb!"),
        "Bearer [redacted] and Bearer [redacted]!"
    );
    // token chars include . _ ~ + / = -
    assert_eq!(sanitize_text("x Bearer .~+/=-9z"), "x Bearer [redacted]");
}

#[test]
fn short_or_missing_token_not_redacted() {
    // fewer than 8 token units -> no match.
    assert_eq!(sanitize_text("Bearer abc"), "Bearer abc");
    // no whitespace after keyword -> no match.
    assert_eq!(sanitize_text("Bearerabc"), "Bearerabc");
    // keyword alone.
    assert_eq!(sanitize_text("Bearer"), "Bearer");
    // token char boundary: space stops the run; a 7-char run is not redacted.
    assert_eq!(sanitize_text("Bearer abcdefg rest"), "Bearer abcdefg rest");
}

// ---- inline tests lifted from source port.rs cfg(test) modules ----

#[test]
fn api_descriptors_pin_js_semantics() {
    use openproxy_cli::api::{
        create_api_key, get_cli_tool_settings, get_combo_by_id, get_oauth_auth_url,
        get_provider_by_id, oauth_redirect_uri, reset_cli_tool_settings, update_settings,
    };
    // client.js:186 `${id}` -> String(): undefined/absent -> "undefined"
    let undef = js_values::js::undefined();
    assert_eq!(
        get_provider_by_id(&undef)["path"],
        "/api/providers/undefined"
    );
    assert_eq!(get_combo_by_id(&json!(0))["path"], "/api/combos/0");
    // :227 strict === "codex"
    assert_eq!(
        oauth_redirect_uri(&json!("codex")),
        "http://localhost:1455/auth/callback"
    );
    assert_eq!(
        oauth_redirect_uri(&json!("Codex")),
        "http://localhost:20128/callback"
    );
    assert!(
        get_oauth_auth_url(&json!("codex"))["path"]
            .as_str()
            .unwrap()
            .contains("redirect_uri=http%3A%2F%2Flocalhost%3A1455%2Fauth%2Fcallback")
    );
    // :371/:392 `profile ? ...` truthiness: "" falsy, "false" truthy, [] truthy
    assert_eq!(
        get_cli_tool_settings(&json!("claude"), Some(&json!("")))["path"],
        "/api/cli-tools/claude-settings"
    );
    assert_eq!(
        get_cli_tool_settings(&json!("claude"), Some(&json!("false")))["path"],
        "/api/cli-tools/claude-settings?profile=false"
    );
    assert_eq!(
        get_cli_tool_settings(&json!("claude"), Some(&json!([])))["path"],
        "/api/cli-tools/claude-settings?profile="
    );
    assert_eq!(
        reset_cli_tool_settings(&json!("codex"), Some(&json!("a b")))["method"],
        "DELETE"
    );
    // :299 body { name }
    assert_eq!(create_api_key(json!("k"))["body"], json!({"name": "k"}));
    assert_eq!(update_settings(json!({"x": 1}))["method"], "PATCH");
}

#[test]
fn utils_stop_pure_skips_self_and_dead() {
    use openproxy_cli::utils::stop_recorded_instance_pure;
    // launcherProcess.js:126-140: [serverPid, cliPid] minus self, alive only.
    let rec = json!({"cliPid": 10, "serverPid": 20});
    let killed = stop_recorded_instance_pure(Some(&rec), 20, |_| true, |_| true, |_| Ok(()));
    assert_eq!(killed, vec![10]); // serverPid == selfPid skipped
    let killed = stop_recorded_instance_pure(Some(&rec), 99, |p| p == 20, |_| true, |_| Ok(()));
    assert_eq!(killed, vec![20]);
    let killed =
        stop_recorded_instance_pure(Some(&rec), 99, |_| true, |_| true, |_| Err("gone".into()));
    assert!(killed.is_empty()); // kill errors swallowed
    assert!(stop_recorded_instance_pure(None, 1, |_| true, |_| true, |_| Ok(())).is_empty());
}
