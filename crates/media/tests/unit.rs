//! Merged unit tests, adapted from the source crates' `tests/unit.rs`.
//! Assertions verbatim; only import paths changed. Identical source
//! pairs (usage-chart/usage-stats, usage-logs/usage-request-logs) appear once.
use serde_json::{Map, json};

// ---- api-tts-deepgram-voices ----
use openproxy_media::voices::deepgram::{
    gender_of, group_voices, model_languages, shape_response, tts_models,
};
#[test]
fn languages_and_gender() {
    // route.js:33-49
    let m = json!({"canonical_name": "aura-2-thalia-en", "name": "Thalia", "languages": ["en"], "metadata": {"tags": ["masculine"]}});
    assert_eq!(model_languages(&m), vec!["en".to_string()]);
    assert_eq!(gender_of(&m), "masculine");
    // No languages array: last canonical_name segment (route.js:35).
    let fallback = json!({"canonical_name": "aura-2-andromeda-es"});
    assert_eq!(model_languages(&fallback), vec!["es".to_string()]);
    let bare = json!({});
    assert_eq!(model_languages(&bare), vec!["en".to_string()]);
    assert_eq!(tts_models(&json!({"tts": [1]})).len(), 1);
    assert_eq!(tts_models(&json!({})).len(), 0);
}

#[test]
fn grouping_dedupes_and_sorts() {
    // route.js:38-56
    let models = vec![
        json!({"canonical_name": "aura-2-thalia-en", "name": "Thalia", "languages": ["en"], "metadata": {"tags": ["feminine"]}}),
        json!({"canonical_name": "aura-2-thalia-en", "name": "Thalia", "languages": ["en"]}),
        json!({"canonical_name": "aura-2-aster-fr", "name": "Aster", "languages": ["fr"]}),
    ];
    let mut names = Map::new();
    names.insert("en".into(), json!("English"));
    names.insert("fr".into(), json!("French"));
    let (languages, by_lang) = group_voices(&models, &names);
    assert_eq!(languages.len(), 2);
    assert_eq!(languages[0]["name"], json!("English")); // sorted by name (route.js:56)
    assert_eq!(by_lang["en"]["voices"].as_array().unwrap().len(), 1); // deduped (route.js:45)
    assert_eq!(by_lang["en"]["voices"][0]["gender"], json!("feminine"));
    // lang filter shape (route.js:58-61)
    let filtered = shape_response(languages.clone(), by_lang.clone(), Some("en"));
    assert_eq!(filtered["voices"].as_array().unwrap().len(), 1);
    let all = shape_response(languages, by_lang, None);
    assert!(all.get("languages").is_some());
}

// ---- audio-transcriptions ----
use openproxy_media::tts::custom_transport::resolve_custom_model_transport;
#[test]
fn transport_lookup_rules() {
    let models = vec![
        json!({"type": "llm", "providerAlias": "g", "id": "m1", "transport": "x"}),
        json!({"type": "stt", "providerAlias": "g", "id": "m2", "transport": "  "}),
        json!({"type": "stt", "providerAlias": "g", "id": "m1", "transport": " gemini-live "}),
    ];
    assert_eq!(
        resolve_custom_model_transport(&models, "g", "m1"),
        Some("gemini-live".to_string())
    );
    assert_eq!(resolve_custom_model_transport(&models, "g", "m2"), None);
    assert_eq!(resolve_custom_model_transport(&models, "other", "m1"), None);
    assert_eq!(resolve_custom_model_transport(&[], "g", "m1"), None);
}

// ---- audio-voices ----
use openproxy_media::voices::audio::{
    encode_uri_component, is_valid_provider, list_body, provider_api_keys, provider_error_body,
    provider_url, raw_voices, shape_voice, url_with_lang,
};

#[test]
fn provider_urls() {
    // route.js:5-11 PROVIDER_API
    assert_eq!(
        provider_url("edge-tts", "https://x").as_deref(),
        Some("https://x/api/media-providers/tts/voices?provider=edge-tts")
    );
    assert_eq!(
        provider_url("elevenlabs", "https://x").as_deref(),
        Some("https://x/api/media-providers/tts/elevenlabs/voices")
    );
    assert_eq!(provider_url("bogus", "https://x"), None);
    assert!(is_valid_provider("deepgram"));
    assert!(!is_valid_provider("google"));
    assert_eq!(
        provider_api_keys(),
        [
            "elevenlabs",
            "deepgram",
            "inworld",
            "edge-tts",
            "local-device"
        ]
    );
}

#[test]
fn provider_error_lists_keys() {
    // route.js:29: Object.keys(PROVIDER_API).join(", ")
    assert_eq!(
        provider_error_body()["error"]["message"],
        json!("provider must be one of: elevenlabs, deepgram, inworld, edge-tts, local-device")
    );
    assert_eq!(
        provider_error_body()["error"]["type"],
        json!("invalid_request_error")
    );
}

#[test]
fn lang_appending() {
    // route.js:41: baseUrl.includes("?") ? "&" : "?"
    assert_eq!(
        url_with_lang("https://x/v?provider=edge-tts", Some("en")),
        "https://x/v?provider=edge-tts&lang=en"
    );
    assert_eq!(
        url_with_lang("https://x/v", Some("en")),
        "https://x/v?lang=en"
    );
    assert_eq!(url_with_lang("https://x/v", None), "https://x/v");
    assert_eq!(encode_uri_component("en US"), "en%20US");
}

#[test]
fn voice_shaping() {
    // route.js:53-65
    let data =
        json!({"voices": [{"id": "v1", "name": "Alice", "lang": "en", "gender": "feminine"}]});
    let rows = raw_voices(&data, true);
    assert_eq!(rows.len(), 1);
    let row = shape_voice(&rows[0], "el");
    assert_eq!(
        row,
        json!({"id": "v1", "name": "Alice", "lang": "en", "gender": "feminine", "model": "el/v1"})
    );
    // No-lang path flattens byLang (route.js:55).
    let grouped = json!({"byLang": {"en": {"voices": [{"id": "a"}]}, "fr": {"voices": [{"id": "b"}, {"id": "c"}]}}});
    assert_eq!(raw_voices(&grouped, false).len(), 3);
    assert_eq!(list_body(vec![row])["object"], json!("list"));
}

// ---- elevenlabs-voices ----
use openproxy_media::voices::elevenlabs::group_voices as el_group_voices;
#[test]
fn grouping_and_dedupe() {
    let voices = vec![
        json!({"voice_id": "v1", "name": "Alice", "category": "premade", "labels": {"language": "en", "gender": "female"}, "verified_languages": [{"language": "en"}, {"language": "de"}]}),
        json!({"voice_id": "v1", "name": "Alice", "labels": {"language": "en"}}),
        json!({"voice_id": "v2", "name": "Bob", "is_owner": true}),
    ];
    let grouped = el_group_voices(&voices, |c| c.to_uppercase());
    let en = grouped.get("en").unwrap();
    assert_eq!(en["name"], json!("EN"));
    assert_eq!(en["voices"].as_array().unwrap().len(), 2);
    assert_eq!(en["voices"][0]["free_users_allowed"], json!(true));
    assert_eq!(en["voices"][0]["gender"], json!("female"));
    assert_eq!(en["voices"][1]["free_users_allowed"], json!(true));
    let de = grouped.get("de").unwrap();
    assert_eq!(de["voices"].as_array().unwrap().len(), 1);
    assert_eq!(de["voices"][0]["lang"], json!("de"));
}

// ---- tts-providers ----
use openproxy_media::tts::{
    ModelVoice, TtsAdapter, gemini_voices, get_tts_adapter, parse_model_voice,
};

#[test]
fn adapter_lookup() {
    assert_eq!(get_tts_adapter("gemini"), Some(TtsAdapter::Gemini));
    assert_eq!(get_tts_adapter("google-tts"), Some(TtsAdapter::GoogleTts));
    assert!(TtsAdapter::GoogleTts.no_auth());
    assert!(TtsAdapter::EdgeTts.no_auth());
    assert!(TtsAdapter::LocalDevice.no_auth());
    assert!(!TtsAdapter::Gemini.no_auth());
    assert_eq!(TtsAdapter::Gemini.key(), "gemini");
    for p in ["GEMINI", "gemini ", "toString", "__proto__", "", "x"] {
        assert_eq!(get_tts_adapter(p), None, "{p}");
    }
}

#[test]
fn gemini_voices_table() {
    let v = gemini_voices();
    assert_eq!(v.len(), 30);
    assert_eq!(v[0].voice_id, "Zephyr");
    assert_eq!(v[0].language, "en");
    assert_eq!(v[0].gender, "Female");
    assert!(v.iter().all(|x| x.voice_id == x.name));
}

#[test]
fn parse_model_voice_paths() {
    // Empty model → verbatim defaults.
    assert_eq!(
        parse_model_voice("", Some("dm"), Some("dv"), &[]),
        ModelVoice {
            model_id: "dm".into(),
            voice_id: "dv".into()
        }
    );
    assert_eq!(
        parse_model_voice("", None, None, &[]),
        ModelVoice {
            model_id: "".into(),
            voice_id: "".into()
        }
    );

    // Exact known-model match → default voice verbatim.
    assert_eq!(
        parse_model_voice("gemini", None, Some("Aoede"), &["gemini", "openai"]),
        ModelVoice {
            model_id: "gemini".into(),
            voice_id: "Aoede".into()
        }
    );

    // Prefix match "{id}/…" → voice is the suffix.
    assert_eq!(
        parse_model_voice("gemini/Zephyr", None, None, &["gemini"]),
        ModelVoice {
            model_id: "gemini".into(),
            voice_id: "Zephyr".into()
        }
    );

    // Longest known id wins (sorted desc by length).
    assert_eq!(
        parse_model_voice("abc-def/x", None, None, &["abc", "abc-def"]),
        ModelVoice {
            model_id: "abc-def".into(),
            voice_id: "x".into()
        }
    );

    // lastIndexOf("/") split at i > 0.
    assert_eq!(
        parse_model_voice("openai/gpt-4o", None, None, &[]),
        ModelVoice {
            model_id: "openai".into(),
            voice_id: "gpt-4o".into()
        }
    );
    // i == 0 → no split → fallback.
    assert_eq!(
        parse_model_voice("/x", None, None, &[]),
        ModelVoice {
            model_id: "/x".into(),
            voice_id: "/x".into()
        }
    );
    // Trailing slash: i>0 → modelId before, voiceId "".
    assert_eq!(
        parse_model_voice("a/", None, None, &[]),
        ModelVoice {
            model_id: "a".into(),
            voice_id: "".into()
        }
    );

    // Fallback: `default || model` — empty default is falsy.
    assert_eq!(
        parse_model_voice("m", Some(""), Some("dv"), &[]),
        ModelVoice {
            model_id: "m".into(),
            voice_id: "dv".into()
        }
    );
    assert_eq!(
        parse_model_voice("m", Some("dm"), None, &[]),
        ModelVoice {
            model_id: "dm".into(),
            voice_id: "m".into()
        }
    );
}

#[test]
fn utf16_slicing_with_astral_chars() {
    // "𝄞" is 2 UTF-16 units; slice indices are unit-based.
    let r = parse_model_voice("id/𝄞x", None, None, &["id"]);
    assert_eq!(r.model_id, "id");
    assert_eq!(r.voice_id, "𝄞x");
}

// ---- tts-voices ----
use openproxy_media::voices::query::{error_body, parse_query, status_for};
#[test]
fn provider_defaults_to_edge_tts() {
    // route.js:11: searchParams.get("provider") || "edge-tts"
    let (p, lang, key) = parse_query(&json!({}));
    assert_eq!(p, "edge-tts");
    assert_eq!(lang, None);
    assert_eq!(key, None);
    let (p, lang, key) = parse_query(
        &json!({"searchParams": {"provider": "elevenlabs", "lang": "en", "apiKey": "k1"}}),
    );
    assert_eq!(p, "elevenlabs");
    assert_eq!(lang.as_deref(), Some("en"));
    assert_eq!(key.as_deref(), Some("k1"));
    // Empty provider is falsy too.
    let (p, _, _) = parse_query(&json!({"searchParams": {"provider": ""}}));
    assert_eq!(p, "edge-tts");
}

#[test]
fn status_reflects_error_field() {
    // route.js:13: data.error ? 400 : 200
    assert_eq!(status_for(&json!({"voices": []})), 200);
    assert_eq!(status_for(&json!({"error": "boom"})), 400);
    assert_eq!(status_for(&json!({"error": ""})), 200);
}

#[test]
fn error_body_fallback() {
    // route.js:15: err.message || "Failed to fetch voices"
    assert_eq!(error_body("boom"), json!({"error": "boom"}));
    assert_eq!(error_body(""), json!({"error": "Failed to fetch voices"}));
}

// ---- video-core ----
use openproxy_media::video::{SecretStrings, VideoConfig, sanitize_text, video_config};
#[test]
fn registry_exposes_seven_video_configs() {
    assert_eq!(
        video_config("grok-web"),
        Some(VideoConfig {
            executor_driven: true,
            ..Default::default()
        })
    );
    let openrouter = video_config("openrouter").expect("openrouter config");
    assert_eq!(
        openrouter.to_value(),
        json!({
            "baseUrl": "https://openrouter.ai/api/v1/videos",
            "headers": {
                "HTTP-Referer": "https://endpoint-proxy.local",
                "X-Title": "Endpoint Proxy"
            }
        })
    );
    assert_eq!(
        video_config("xai").and_then(|c| c.base_url).as_deref(),
        Some("https://api.x.ai/v1/videos")
    );
    assert_eq!(
        video_config("vertex").and_then(|c| c.base_url).as_deref(),
        Some("https://aiplatform.googleapis.com")
    );
    for id in ["muse-web", "veoaifree-web", "uc-web"] {
        assert!(video_config(id).is_some_and(|c| c.executor_driven && c.base_url.is_none()));
    }
    for id in ["", "XAI", "unknown", "openrouter/", "openrouter\n"] {
        assert_eq!(video_config(id), None, "provider {id:?}");
    }
}

#[test]
fn falsy_text_passes_through_unchanged() {
    let creds = SecretStrings {
        api_key: Some("abcdefgh".into()),
        ..Default::default()
    };
    for text in ["", "0", "false", "null", "undefined"] {
        assert_eq!(sanitize_text(text, &creds), text);
    }
}

#[test]
fn redacts_bearer_with_js_whitespace_and_case_insensitive_prefix() {
    let empty = SecretStrings::default();
    assert_eq!(
        sanitize_text("Authorization: Bearer abc.def-ghi_jkl", &empty),
        "Authorization: Bearer [redacted]"
    );
    assert_eq!(
        sanitize_text("bEaReR\u{00a0}\u{feff}abcdefgh tail", &empty),
        "Bearer [redacted] tail"
    );
    assert_eq!(
        sanitize_text("Bearer tok___=+-~", &empty),
        "Bearer [redacted]"
    );
}

#[test]
fn keeps_short_or_malformed_bearer_candidates() {
    let empty = SecretStrings::default();
    assert_eq!(sanitize_text("Bearer short", &empty), "Bearer short");
    assert_eq!(
        sanitize_text("Bearer \u{2003}abc", &empty),
        "Bearer \u{2003}abc"
    );
    assert_eq!(
        sanitize_text("Bearer abc\u{00e9}defgh", &empty),
        "Bearer abc\u{00e9}defgh"
    );
    assert_eq!(
        sanitize_text("XBearer abcdefgh", &empty),
        "XBearer [redacted]"
    );
}

#[test]
fn redacts_all_bearer_occurrences_and_credential_values() {
    let empty = SecretStrings::default();
    assert_eq!(
        sanitize_text("Bearer abcdefgh / bearer ZZZZ1111", &empty),
        "Bearer [redacted] / Bearer [redacted]"
    );
    let creds = SecretStrings {
        access_token: Some("access-value-123".into()),
        refresh_token: Some("refresh-value-456".into()),
        api_key: Some("apikey-value-789".into()),
    };
    assert_eq!(
        sanitize_text(
            "oops access-value-123 and refresh-value-456 / apikey-value-789",
            &creds
        ),
        "oops [redacted] and [redacted] / [redacted]"
    );
    let short = SecretStrings {
        api_key: Some("short".into()),
        ..Default::default()
    };
    assert_eq!(sanitize_text("key short stays", &short), "key short stays");
}

#[test]
fn redaction_order_matches_js_bearer_first_then_credentials() {
    // The JS original replaces the bearer match before the literal
    // credential needles; a credential containing a bearer prefix must
    // therefore be searched for in the already-redacted text.
    let creds = SecretStrings {
        access_token: Some("abcdefgh".into()),
        ..Default::default()
    };
    assert_eq!(
        sanitize_text("Bearer abcdefgh", &creds),
        "Bearer [redacted]"
    );
    assert_eq!(sanitize_text("", &creds), "");
}

// ---- video-generations ----
use openproxy_media::video::generations_cors::cors_headers as gen_cors_headers;
#[test]
fn cors_headers_pinned() {
    assert_eq!(
        gen_cors_headers(),
        json!({
            "Access-Control-Allow-Origin": "*",
            "Access-Control-Allow-Methods": "POST, OPTIONS",
            "Access-Control-Allow-Headers": "*",
        })
    );
}

// ---- video-providers ----
use openproxy_media::video::{VideoAdapter, get_video_adapter};
#[test]
fn known_providers() {
    assert_eq!(
        get_video_adapter("openrouter"),
        Some(VideoAdapter::OpenRouter)
    );
    assert_eq!(get_video_adapter("vertex"), Some(VideoAdapter::Vertex));
}

#[test]
fn unknown_and_case_sensitive() {
    for p in ["OPENROUTER", "openrouter ", "Vertex", "prototype", "", "x"] {
        assert_eq!(get_video_adapter(p), None, "{p}");
    }
}

// ---- video-status ----
use openproxy_media::video::status_cors::cors_headers as status_cors_headers;
#[test]
fn cors_headers_pinned_video_status() {
    assert_eq!(
        status_cors_headers(),
        json!({
            "Access-Control-Allow-Origin": "*",
            "Access-Control-Allow-Methods": "GET, OPTIONS",
            "Access-Control-Allow-Headers": "*",
        })
    );
}

// ---- videos-extensions ----
use openproxy_media::video::extensions_cors::cors_headers as ext_cors_headers;
#[test]
fn cors_headers_pinned_videos_extensions() {
    assert_eq!(
        ext_cors_headers(),
        json!({
            "Access-Control-Allow-Origin": "*",
            "Access-Control-Allow-Methods": "POST, OPTIONS",
            "Access-Control-Allow-Headers": "*",
        })
    );
}
