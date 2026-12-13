#![forbid(unsafe_code)]

use serde_json::{Map, Value};

/// Decode a JS string-ish value (plain or `$utf16` marker) lossily.
fn js_string(v: &Value) -> String {
    js_values::js::string_units(v)
        .map(|u| String::from_utf16_lossy(&u))
        .unwrap_or_default()
}

fn js_string_vec(v: Option<&Value>) -> Option<Vec<String>> {
    v?.as_array().map(|items| {
        items
            .iter()
            .map(|x| {
                js_values::js::string_units(x)
                    .map(|u| String::from_utf16_lossy(&u))
                    .unwrap_or_default()
            })
            .collect()
    })
}

/// One row of `listUcImageModels()` — `{ id, ...spec }` for the UC-Web
/// image catalog (`seedream-*`, `nano-banana*`, `gpt-image*`, `wan-*`,
/// `flux-*`, …).
#[derive(Clone, Debug, PartialEq)]
pub struct UcImageModel {
    /// Catalog key (`"seedream-v5"`, `"1.0"`, …) — the upstream model id.
    pub id: String,
    /// Display name (`"Seedream v5"`, …).
    pub name: String,
    /// Alternate upstream id when it differs from `id`
    /// (e.g. `"wan-2.6-image"` → `"wan-2.6"`).
    pub upstream: Option<String>,
    /// Supported aspect ratios (`"1:1"`, `"16:9"`, …); always present,
    /// possibly empty.
    pub aspects: Vec<String>,
    /// Supported output resolutions (`"1k"`, `"2k"`, `"4k"`, `"8k"`).
    pub resolutions: Option<Vec<String>>,
    /// Supported quality tiers (`"medium"`, `"high"`).
    pub qualities: Option<Vec<String>>,
}

impl UcImageModel {
    /// Rebuild the JS `{ id, ...spec }` object shape.
    pub fn to_value(&self) -> Value {
        let mut o = Map::new();
        o.insert("id".into(), Value::String(self.id.clone()));
        o.insert("name".into(), Value::String(self.name.clone()));
        if let Some(u) = &self.upstream {
            o.insert("upstream".into(), Value::String(u.clone()));
        }
        o.insert(
            "aspects".into(),
            Value::Array(
                self.aspects
                    .iter()
                    .map(|a| Value::String(a.clone()))
                    .collect(),
            ),
        );
        if let Some(r) = &self.resolutions {
            o.insert(
                "resolutions".into(),
                Value::Array(r.iter().map(|x| Value::String(x.clone())).collect()),
            );
        }
        if let Some(q) = &self.qualities {
            o.insert(
                "qualities".into(),
                Value::Array(q.iter().map(|x| Value::String(x.clone())).collect()),
            );
        }
        Value::Object(o)
    }

    fn from_row(row: &Value) -> Option<Self> {
        let o = row.as_object()?;
        Some(Self {
            id: js_string(o.get("id")?),
            name: js_string(o.get("name")?),
            upstream: o.get("upstream").map(js_string),
            aspects: js_string_vec(o.get("aspects")).unwrap_or_default(),
            resolutions: js_string_vec(o.get("resolutions")),
            qualities: js_string_vec(o.get("qualities")),
        })
    }
}

/// One row of `listUcVideoModels()` — `{ id, ...spec }` for the UC-Web
/// video catalog (`default`, `turbo`, `wan-*`, `sora-*`, `seedance-*`,
/// `vidu-*`, …).
#[derive(Clone, Debug, PartialEq)]
pub struct UcVideoModel {
    /// Catalog key.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Alternate upstream id when it differs from `id`.
    pub upstream: Option<String>,
    /// Text-to-video capable.
    pub t2v: Option<bool>,
    /// Image-to-video capable.
    pub i2v: Option<bool>,
    /// Generates audio.
    pub audio: Option<bool>,
    /// Supported aspect ratios (`"auto"`, `"16:9"`, …).
    pub aspects: Option<Vec<String>>,
    /// Supported resolutions (`"480p"`, `"720p"`).
    pub resolutions: Option<Vec<String>>,
    /// Supported clip lengths in seconds.
    pub seconds: Option<Vec<u64>>,
}

impl UcVideoModel {
    /// Rebuild the JS `{ id, ...spec }` object shape.
    pub fn to_value(&self) -> Value {
        let mut o = Map::new();
        o.insert("id".into(), Value::String(self.id.clone()));
        o.insert("name".into(), Value::String(self.name.clone()));
        if let Some(u) = &self.upstream {
            o.insert("upstream".into(), Value::String(u.clone()));
        }
        if let Some(b) = self.t2v {
            o.insert("t2v".into(), Value::Bool(b));
        }
        if let Some(b) = self.i2v {
            o.insert("i2v".into(), Value::Bool(b));
        }
        if let Some(a) = &self.aspects {
            o.insert(
                "aspects".into(),
                Value::Array(a.iter().map(|x| Value::String(x.clone())).collect()),
            );
        }
        if let Some(r) = &self.resolutions {
            o.insert(
                "resolutions".into(),
                Value::Array(r.iter().map(|x| Value::String(x.clone())).collect()),
            );
        }
        if let Some(s) = &self.seconds {
            o.insert(
                "seconds".into(),
                Value::Array(s.iter().map(|n| Value::from(*n)).collect()),
            );
        }
        if let Some(b) = self.audio {
            o.insert("audio".into(), Value::Bool(b));
        }
        Value::Object(o)
    }

    fn from_row(row: &Value) -> Option<Self> {
        let o = row.as_object()?;
        Some(Self {
            id: js_string(o.get("id")?),
            name: js_string(o.get("name")?),
            upstream: o.get("upstream").map(js_string),
            t2v: o.get("t2v").and_then(Value::as_bool),
            i2v: o.get("i2v").and_then(Value::as_bool),
            audio: o.get("audio").and_then(Value::as_bool),
            aspects: js_string_vec(o.get("aspects")),
            resolutions: js_string_vec(o.get("resolutions")),
            seconds: o.get("seconds").and_then(Value::as_array).map(|items| {
                items
                    .iter()
                    .filter_map(|n| js_values::js::as_number(n).map(|f| f as u64))
                    .collect()
            }),
        })
    }
}

fn decode_rows<T>(value: Value, f: fn(&Value) -> Option<T>) -> Vec<T> {
    value
        .as_array()
        .map(|rows| rows.iter().filter_map(f).collect())
        .unwrap_or_default()
}

/// `listUcImageModels()` — the UC-Web image model catalog in table order.
pub fn list_uc_image_models() -> Vec<UcImageModel> {
    let out = list_uc_image_models_value().unwrap_or(Value::Null);
    decode_rows(out, UcImageModel::from_row)
}

/// `listUcVideoModels()` — the UC-Web video model catalog in table order.
pub fn list_uc_video_models() -> Vec<UcVideoModel> {
    let out = list_uc_video_models_value().unwrap_or(Value::Null);
    decode_rows(out, UcVideoModel::from_row)
}

// ---- ported engine section ----
use serde_json::json;

fn uc_image_models() -> Value {
    json!({
        "seedream-v4.5": { "name": "Seedream v4.5", "aspects": ["1:1", "16:9", "9:16", "4:3", "3:4"] },
        "seedream-v5": { "name": "Seedream v5", "aspects": ["1:1", "16:9", "9:16", "4:3", "3:4", "3:2", "2:3"] },
        "seedream-v5-flash": { "name": "Seedream v5 Flash", "aspects": ["1:1", "16:9", "9:16", "4:3", "3:4", "3:2", "2:3", "4:5", "5:4", "21:9"], "resolutions": ["1k", "1.5k", "2k"] },
        "nano-banana-pro-ultra": { "name": "Nano Banana Pro Ultra", "aspects": ["1:1", "3:2", "2:3", "3:4", "4:3", "4:5", "5:4", "9:16", "16:9", "21:9"], "resolutions": ["4k", "8k"] },
        "nano-banana-pro": { "name": "Nano Banana Pro", "aspects": ["1:1", "2:3", "3:2", "3:4", "4:3", "4:5", "5:4", "9:16", "16:9", "21:9"], "resolutions": ["1k", "2k", "4k"] },
        "nano-banana": { "name": "Nano Banana", "aspects": ["1:1", "9:16", "16:9", "3:4", "4:3", "3:2", "2:3", "5:4", "4:5", "21:9"] },
        "nano-banana-2": { "name": "Nano Banana 2", "aspects": ["1:1", "3:2", "2:3", "3:4", "4:3", "4:5", "5:4", "9:16", "16:9", "21:9"], "resolutions": ["1k", "2k", "4k"] },
        "gpt-image": { "name": "GPT Image 1.5", "aspects": ["1:1", "2:3", "3:2"], "qualities": ["medium", "high"] },
        "gpt-image-2": { "name": "GPT Image 2", "aspects": ["1:1", "3:2", "2:3", "3:4", "4:3", "4:5", "5:4", "9:16", "16:9", "21:9"] },
        "gpt-image-2.5-flare": { "name": "GPT Image 2.5 Flare", "aspects": ["1:1", "3:2", "2:3", "3:4", "4:3", "4:5", "5:4", "9:16", "16:9", "21:9", "2:1", "1:2", "3:1", "1:3", "9:21"] },
        "gpt-image-2.5-sunburst": { "name": "GPT Image 2.5 Sunburst", "aspects": ["1:1", "3:2", "2:3", "3:4", "4:3", "4:5", "5:4", "9:16", "16:9", "21:9", "2:1", "1:2", "3:1", "1:3", "9:21"] },
        "wan-2.6": { "name": "Wan 2.6", "aspects": ["1:1", "4:3", "3:4", "3:2", "2:3"] },
        "wan-2.6-image": { "name": "Wan 2.6", "upstream": "wan-2.6", "aspects": ["1:1", "4:3", "3:4", "3:2", "2:3"] },
        "wan-2.7-text-to-image": { "name": "Wan 2.7", "aspects": ["1:1", "16:9", "9:16", "4:3", "3:4", "3:2", "2:3"] },
        "wan-2.7-text-to-image-pro": { "name": "Wan 2.7 Pro", "aspects": ["1:1", "16:9", "9:16", "4:3", "3:4", "3:2", "2:3"] },
        "prefect-pony-xl": { "name": "Prefect Pony XL", "aspects": ["1:1", "16:9", "9:16", "4:3", "3:4", "3:2", "2:3"] },
        "1.0": { "name": "Flux.1", "aspects": [] },
        "1.1": { "name": "Flux.1.1", "aspects": [] },
        "1.2": { "name": "Wan 2.6 (Flux tier)", "aspects": [] },
        "2.0": { "name": "Flux.2", "aspects": [] },
        "flux-2-max": { "name": "Flux 2 Max", "aspects": [] },
        "SDXL": { "name": "SDXL uncensored", "aspects": [] },
        "realism": { "name": "Realism", "aspects": [] },
        "realism-2": { "name": "Realism 2", "aspects": [] },
        "z-image-turbo": { "name": "Z Image Turbo", "aspects": [] }
    })
}

fn uc_video_models() -> Value {
    json!({
        "default": { "name": "Standard", "t2v": true, "i2v": true, "aspects": ["auto", "16:9", "9:16", "1:1"], "resolutions": ["480p", "720p"], "seconds": [5, 8] },
        "turbo": { "name": "Turbo", "t2v": true, "i2v": true, "aspects": ["auto", "16:9", "9:16", "1:1"], "resolutions": ["480p", "720p"], "seconds": [5, 8] },
        "wan-2.2-uncensored-v2": { "name": "Wan Ultra Uncensored v2", "t2v": true, "i2v": true, "aspects": ["auto", "16:9", "9:16", "1:1"], "resolutions": ["480p", "720p"], "seconds": [5, 8] },
        "wan-2.2-uncensored": { "name": "Wan Ultra Uncensored", "t2v": true, "i2v": true, "aspects": ["auto", "16:9", "9:16", "1:1"], "resolutions": ["480p", "720p"], "seconds": [5, 8] },
        "wan-2.6": { "name": "Wan v2.6", "t2v": true, "i2v": true, "aspects": ["auto", "16:9", "9:16", "1:1"], "seconds": [5, 8] },
        "wan-2.6-ultra": { "name": "Wan 2.6 Ultra Uncensored", "t2v": true, "i2v": true },
        "wan-2.7": { "name": "Wan 2.7", "t2v": true, "i2v": true },
        "wan-2.7-pro": { "name": "Wan 2.7 Pro", "t2v": true, "i2v": true },
        "wan-2.7-uncensored": { "name": "Wan 2.7 Uncensored", "t2v": true, "i2v": true },
        "wan-2.7-uncensored-v2": { "name": "Wan 2.7 Uncensored v2", "t2v": true, "i2v": true },
        "wan-3.0": { "name": "Wan 3.0", "t2v": true, "i2v": true, "audio": true },
        "wan-3.0-uncensored": { "name": "Wan 3.0 Uncensored", "t2v": true, "i2v": true, "audio": true },
        "wan-3.0-uncensored-pro": { "name": "Wan 3.0 Uncensored Pro", "t2v": true, "i2v": true, "audio": true },
        "sora-2": { "name": "Sora 2", "t2v": true, "i2v": true, "seconds": [4, 8, 12] },
        "sora-2-pro": { "name": "Sora 2 Pro", "t2v": true, "i2v": true, "seconds": [4, 8, 12] },
        "grok-imagine-video": { "name": "Grok Imagine Video", "t2v": true, "i2v": true },
        "bytedance-seedance-2.0": { "name": "Seedance 2.0", "t2v": true, "i2v": true },
        "seedance-2.0-fast": { "name": "Seedance 2.0 Fast", "t2v": true, "i2v": true },
        "seedance-2.0-uncensored": { "name": "Seedance 2.0 Uncensored", "t2v": true, "i2v": true, "audio": true },
        "seedance-2.0-fast-uncensored": { "name": "Seedance 2.0 Fast Uncensored", "t2v": true, "i2v": true, "audio": true },
        "seedance-2.0-mini-uncensored": { "name": "Seedance 2.0 Mini Uncensored", "t2v": true, "i2v": true, "audio": true },
        "seedance-2.0-mini-turbo": { "name": "Seedance 2.0 Mini Turbo Uncensored", "t2v": true, "i2v": true, "audio": true },
        "seedance-v1.5-pro-uncensored": { "name": "Seedance v1.5 Pro Uncensored", "t2v": true, "i2v": true, "audio": true },
        "seedance-2.5-uncensored": { "name": "Seedance 2.5 Uncensored", "t2v": true, "i2v": true, "audio": true },
        "seedance-2.5": { "name": "Seedance 2.5", "t2v": true, "i2v": true, "audio": true },
        "vidu-q3-uncensored": { "name": "Vidu Q3 Uncensored", "t2v": true, "i2v": true },
        "av-gen-v2": { "name": "AV-Gen v2 with audio", "t2v": true, "i2v": true, "audio": true },
        "cosmos-predict": { "name": "Cosmos Predict 2.5", "t2v": true, "i2v": true },
        "minimax-h3": { "name": "MiniMax H3", "t2v": true, "i2v": true },
        "happyhorse-1.0": { "name": "Happy Horse 1.0", "t2v": true, "i2v": true },
        "wan/v2.2-a14b": { "name": "Wan v2.2-a14b", "t2v": true, "i2v": true }
    })
}

/// `Object.entries(table).map(([id, spec]) => ({ id, ...spec }))`.
fn list_models(table: &Value) -> Value {
    let mut out = Vec::new();
    if let Value::Object(map) = table {
        for (id, spec) in map {
            let mut row = Map::new();
            row.insert("id".to_string(), Value::String(id.clone()));
            if let Value::Object(spec_map) = spec {
                for (k, v) in spec_map {
                    row.insert(k.clone(), v.clone());
                }
            }
            out.push(Value::Object(row));
        }
    }
    Value::Array(out)
}

/// Port of `listUcImageModels` (`open-sse/executors/uc-web.js:109`).
pub fn list_uc_image_models_value() -> Result<serde_json::Value, String> {
    Ok(list_models(&uc_image_models()))
}

/// Port of `listUcVideoModels` (`open-sse/executors/uc-web.js:113`).
pub fn list_uc_video_models_value() -> Result<serde_json::Value, String> {
    Ok(list_models(&uc_video_models()))
}
