//! Voice catalogs: Deepgram model grouping by language, ElevenLabs
//! primary/verified-language grouping, OpenAI-style audio voice rows,
//! and the generic TTS voices query shaping. Upstream fetches, DB
//! lookups and `Intl.DisplayNames` stay JS-side (names are passed in).

pub mod deepgram {
    use serde_json::{Map, Value, json};

    /// `data.tts || []` (`route.js:28`).
    pub fn tts_models(data: &Value) -> Vec<Value> {
        data.get("tts")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    }

    /// Languages of one model (`route.js:33-35`): `m.languages` when a
    /// non-empty array, else the last `-`-separated segment of
    /// `canonical_name`, else `"en"`.
    pub fn model_languages(m: &Value) -> Vec<String> {
        if let Some(langs) = m.get("languages").and_then(Value::as_array)
            && !langs.is_empty()
        {
            return langs
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect();
        }
        let last = m
            .get("canonical_name")
            .and_then(Value::as_str)
            .and_then(|n| n.rsplit('-').next())
            .filter(|s| !s.is_empty());
        vec![last.unwrap_or("en").to_string()]
    }

    /// Gender tag (`route.js:49`): the first of `"masculine"`/`"feminine"`
    /// in `metadata.tags`, else `""`.
    pub fn gender_of(m: &Value) -> String {
        if let Some(tags) = m
            .get("metadata")
            .and_then(|md| md.get("tags"))
            .and_then(Value::as_array)
        {
            for t in tags {
                if let Some(s) = t.as_str()
                    && (s == "masculine" || s == "feminine")
                {
                    return s.to_string();
                }
            }
        }
        String::new()
    }

    /// Groups TTS models by language (`route.js:30-54`), deduping by voice
    /// id within each language, and returns `{ languages, byLang }` with
    /// `languages` sorted by display name (`route.js:56`). `lang_names`
    /// maps a language code to its display name (JS `Intl.DisplayNames`,
    /// `route.js:4,40`); codes absent from the map keep the code itself.
    pub fn group_voices(
        models: &[Value],
        lang_names: &Map<String, Value>,
    ) -> (Vec<Value>, Map<String, Value>) {
        let name_for = |code: &str| -> String {
            lang_names
                .get(code)
                .and_then(Value::as_str)
                .unwrap_or(code)
                .to_string()
        };
        let mut by_lang: Map<String, Value> = Map::new();
        for m in models {
            let voice_id = m
                .get("canonical_name")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .or_else(|| m.get("name").and_then(Value::as_str))
                .unwrap_or_default()
                .to_string();
            let voice_name = m
                .get("name")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or(&voice_id)
                .to_string();
            for code in model_languages(m) {
                let entry = by_lang.entry(code.clone()).or_insert_with(
                    || json!({ "code": code, "name": name_for(&code), "voices": [] }),
                );
                let voices = entry
                    .get_mut("voices")
                    .and_then(Value::as_array_mut)
                    .expect("voices array");
                if !voices
                    .iter()
                    .any(|x| x.get("id").and_then(Value::as_str) == Some(voice_id.as_str()))
                {
                    voices.push(json!({
                        "id": voice_id,
                        "name": voice_name,
                        "gender": gender_of(m),
                        "lang": code,
                    }));
                }
            }
        }
        let mut languages: Vec<Value> = by_lang.values().cloned().collect();
        languages.sort_by(|a, b| {
            let an = a.get("name").and_then(Value::as_str).unwrap_or_default();
            let bn = b.get("name").and_then(Value::as_str).unwrap_or_default();
            an.cmp(bn)
        });
        (languages, by_lang)
    }

    /// Response body (`route.js:58-61`): with a lang filter, `{ voices }`
    /// for that language (empty when unknown); else `{ languages, byLang }`.
    pub fn shape_response(
        languages: Vec<Value>,
        by_lang: Map<String, Value>,
        lang_filter: Option<&str>,
    ) -> Value {
        match lang_filter {
            Some(code) if !code.is_empty() => {
                let voices = by_lang
                    .get(code)
                    .and_then(|e| e.get("voices"))
                    .cloned()
                    .unwrap_or_else(|| json!([]));
                json!({ "voices": voices })
            }
            _ => json!({ "languages": languages, "byLang": by_lang }),
        }
    }
}

pub mod elevenlabs {
    use serde_json::{Map, Value, json};

    /// `addToLang(code, voice)` (`route.js:28`): groups voices by
    /// language code, deduping by `voice_id` within a group. The
    /// display name comes from `Intl.DisplayNames` in JS; here it is
    /// supplied by `lang_name` (JS falls back to the code itself).
    pub fn add_to_lang(
        by_lang: &mut Map<String, Value>,
        code: &str,
        voice: &Value,
        lang_name: &str,
    ) {
        let entry = by_lang
            .entry(code.to_string())
            .or_insert_with(|| json!({"code": code, "name": lang_name, "voices": []}));
        let Some(voices) = entry.get_mut("voices").and_then(Value::as_array_mut) else {
            return;
        };
        let voice_id = voice.get("voice_id");
        if voices
            .iter()
            .any(|v| v.get("id") == voice_id && voice_id.is_some())
        {
            return;
        }
        let gender = voice
            .get("labels")
            .and_then(|l| l.get("gender"))
            .cloned()
            .unwrap_or_else(|| json!(""));
        let free = voice.get("category") == Some(&Value::String("premade".into()))
            || voice.get("is_owner") == Some(&Value::Bool(true));
        voices.push(json!({
            "id": voice.get("voice_id").cloned().unwrap_or(Value::Null),
            "name": voice.get("name").cloned().unwrap_or(Value::Null),
            "gender": gender,
            "lang": code,
            "free_users_allowed": free,
        }));
    }

    /// The grouping loop (`route.js:48`): primary language
    /// (`labels.language || "en"`), then every distinct verified
    /// language. `lang_name_of` supplies display names.
    pub fn group_voices<F: Fn(&str) -> String>(
        voices: &[Value],
        lang_name_of: F,
    ) -> Map<String, Value> {
        let mut by_lang = Map::new();
        for v in voices {
            let primary = v
                .get("labels")
                .and_then(|l| l.get("language"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("en")
                .to_string();
            add_to_lang(&mut by_lang, &primary, v, &lang_name_of(&primary));
            if let Some(verified) = v.get("verified_languages").and_then(Value::as_array) {
                for vl in verified {
                    if let Some(lang) = vl.get("language").and_then(Value::as_str)
                        && !lang.is_empty()
                        && lang != primary
                    {
                        add_to_lang(&mut by_lang, lang, v, &lang_name_of(lang));
                    }
                }
            }
        }
        by_lang
    }
}

pub mod audio {
    use serde_json::{Value, json};

    /// `PROVIDER_API` keys (`route.js:5-11`).
    pub fn provider_api_keys() -> [&'static str; 5] {
        [
            "elevenlabs",
            "deepgram",
            "inworld",
            "edge-tts",
            "local-device",
        ]
    }

    /// Providers with a dedicated voices endpoint (`route.js:6-8`).
    pub fn is_valid_provider(provider: &str) -> bool {
        provider_api_keys().contains(&provider)
    }

    /// `PROVIDER_API[provider](origin)` (`route.js:5-11`).
    pub fn provider_url(provider: &str, origin: &str) -> Option<String> {
        Some(match provider {
            "elevenlabs" => format!("{origin}/api/media-providers/tts/elevenlabs/voices"),
            "deepgram" => format!("{origin}/api/media-providers/tts/deepgram/voices"),
            "inworld" => format!("{origin}/api/media-providers/tts/inworld/voices"),
            "edge-tts" => format!("{origin}/api/media-providers/tts/voices?provider=edge-tts"),
            "local-device" => {
                format!("{origin}/api/media-providers/tts/voices?provider=local-device")
            }
            _ => return None,
        })
    }

    /// Appends `lang` like `route.js:41`: `&lang=...` when the base URL
    /// already has a query string, else `?lang=...`. The lang value is
    /// percent-encoded by the caller (see `encodeURIComponent` at
    /// `route.js:41`); an empty/absent lang returns the base URL.
    pub fn url_with_lang(base_url: &str, lang: Option<&str>) -> String {
        match lang {
            Some(l) if !l.is_empty() => {
                let sep = if base_url.contains('?') { "&" } else { "?" };
                format!("{base_url}{sep}lang={l}")
            }
            _ => base_url.to_string(),
        }
    }

    /// `encodeURIComponent` (`route.js:41`) for the ASCII lang codes this
    /// endpoint receives; reserved characters are percent-encoded UTF-8.
    pub fn encode_uri_component(value: &str) -> String {
        let mut out = String::with_capacity(value.len());
        for &b in value.as_bytes() {
            if b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')'
                )
            {
                out.push(b as char);
            } else {
                out.push_str(&format!("%{b:02X}"));
            }
        }
        out
    }

    /// Error body for the provider guard (`route.js:29`): lists every
    /// `PROVIDER_API` key joined with ", ".
    pub fn provider_error_body() -> Value {
        json!({
            "error": {
                "message": format!("provider must be one of: {}", provider_api_keys().join(", ")),
                "type": "invalid_request_error",
            }
        })
    }

    /// `data.voices || []` / `Object.values(data.byLang || {}).flatMap(l => l.voices || [])`
    /// (`route.js:53-55`).
    pub fn raw_voices(data: &Value, lang: bool) -> Vec<Value> {
        if lang {
            data.get("voices")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
        } else {
            let mut out = Vec::new();
            if let Some(by_lang) = data.get("byLang").and_then(Value::as_object) {
                for entry in by_lang.values() {
                    if let Some(voices) = entry.get("voices").and_then(Value::as_array) {
                        out.extend(voices.iter().cloned());
                    }
                }
            }
            out
        }
    }

    fn str_field(v: &Value, key: &str) -> String {
        // JS `v.lang || ""` / `v.gender || ""` (`route.js:62-63`): only
        // truthy strings survive; everything else becomes "".
        v.get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or_default()
            .to_string()
    }

    /// Voice-row mapping (`route.js:59-65`): `{ id, name, lang || "",
    /// gender || "", model: `${alias}/${v.id}` }`. `id`/`name` pass through
    /// as-is (missing → null).
    pub fn shape_voice(v: &Value, alias: &str) -> Value {
        let id = v.get("id").cloned().unwrap_or(Value::Null);
        let id_str = v.get("id").and_then(Value::as_str).unwrap_or_default();
        json!({
            "id": id,
            "name": v.get("name").cloned().unwrap_or(Value::Null),
            "lang": str_field(v, "lang"),
            "gender": str_field(v, "gender"),
            "model": format!("{alias}/{id_str}"),
        })
    }

    /// `{ object: "list", data }` payload (`route.js:67`).
    pub fn list_body(rows: Vec<Value>) -> Value {
        json!({ "object": "list", "data": rows })
    }
}

pub mod query {
    use serde_json::{Value, json};

    /// Query parsing (`route.js:10-12`): `provider` falls back to
    /// `"edge-tts"` when missing/empty; `lang`/`apiKey` pass through
    /// (`null` when absent).
    pub fn parse_query(request: &Value) -> (String, Option<String>, Option<String>) {
        let params = request.get("searchParams");
        let get = |k: &str| params.and_then(|p| p.get(k)).and_then(Value::as_str);
        let provider = get("provider")
            .filter(|s| !s.is_empty())
            .unwrap_or("edge-tts")
            .to_string();
        (
            provider,
            get("lang").map(str::to_string),
            get("apiKey").map(str::to_string),
        )
    }

    /// Status selection (`route.js:13`): `400` when the payload carries a
    /// truthy `error`, else `200`.
    pub fn status_for(data: &Value) -> u16 {
        match data.get("error") {
            None | Some(Value::Null) | Some(Value::Bool(false)) => 200,
            Some(Value::Number(n)) => {
                if n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()) {
                    400
                } else {
                    200
                }
            }
            Some(Value::String(s)) if s.is_empty() => 200,
            Some(_) => 400,
        }
    }

    /// Error body (`route.js:15`): `{ error: err.message || "Failed to fetch voices" }`.
    pub fn error_body(message: &str) -> Value {
        let msg = if message.is_empty() {
            "Failed to fetch voices"
        } else {
            message
        };
        json!({ "error": msg })
    }
}
