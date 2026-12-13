// ===== `rust/gitbook-constants` (micro-crate `gitbook-constants`) =====
//! The Rust port of `gitbook/constants/`.
//!

use serde_json::{Map, Value, json};

// ---------------------------------------------------------------------------
// Embedded data (gitbook/constants/languages.js, docsConfig.js NAV_STRUCTURE
// and TRANSLATIONS). Const exports (`LANGUAGES`, `LANG_CODES`, `DEFAULT_LANG`,
// `DOCS_CONFIG`) are not function exports; their data lives here.
// ---------------------------------------------------------------------------

fn languages() -> &'static Value {
    static LANGS: std::sync::OnceLock<Value> = std::sync::OnceLock::new();
    LANGS.get_or_init(|| {
        json!([
            { "code": "en", "name": "English", "native": "English", "flag": "🇺🇸" },
            { "code": "vi", "name": "Vietnamese", "native": "Tiếng Việt", "flag": "🇻🇳" },
            { "code": "zh-CN", "name": "Chinese (Simplified)", "native": "简体中文", "flag": "🇨🇳" },
            { "code": "es", "name": "Spanish", "native": "Español", "flag": "🇪🇸" },
            { "code": "ja", "name": "Japanese", "native": "日本語", "flag": "🇯🇵" }
        ])
    })
}

fn lang_codes() -> Vec<String> {
    languages()
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|l| l.get("code").and_then(Value::as_str).map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn nav_structure() -> &'static Value {
    static NAV: std::sync::OnceLock<Value> = std::sync::OnceLock::new();
    NAV.get_or_init(|| {
        json!([
            {
                "key": "gettingStarted",
                "items": [
                    { "key": "introduction", "slug": "" },
                    { "key": "quickStart", "slug": "getting-started/quick-start" },
                    { "key": "installation", "slug": "getting-started/installation" }
                ]
            },
            {
                "key": "providers",
                "items": [
                    { "key": "subscription", "slug": "providers/subscription" },
                    { "key": "cheap", "slug": "providers/cheap" },
                    { "key": "free", "slug": "providers/free" }
                ]
            },
            {
                "key": "features",
                "items": [
                    { "key": "smartRouting", "slug": "features/smart-routing" },
                    { "key": "combos", "slug": "features/combos" },
                    { "key": "quotaTracking", "slug": "features/quota-tracking" }
                ]
            },
            {
                "key": "integration",
                "items": [
                    { "key": "claudeCode", "slug": "integration/claude-code" },
                    { "key": "codex", "slug": "integration/codex" },
                    { "key": "cursor", "slug": "integration/cursor" },
                    { "key": "cline", "slug": "integration/cline" },
                    { "key": "roo", "slug": "integration/roo" },
                    { "key": "continue", "slug": "integration/continue" },
                    { "key": "otherTools", "slug": "integration/other-tools" }
                ]
            },
            {
                "key": "deployment",
                "items": [
                    { "key": "localhost", "slug": "deployment/localhost" },
                    { "key": "cloud", "slug": "deployment/cloud" }
                ]
            },
            {
                "key": "help",
                "items": [
                    { "key": "troubleshooting", "slug": "troubleshooting" },
                    { "key": "faq", "slug": "faq" }
                ]
            }
        ])
    })
}

fn translations() -> &'static Value {
    static T: std::sync::OnceLock<Value> = std::sync::OnceLock::new();
    T.get_or_init(|| {
        json!({
            "en": {
                "gettingStarted": "Getting Started",
                "introduction": "Introduction",
                "quickStart": "Quick Start",
                "installation": "Installation",
                "providers": "Providers",
                "subscription": "Subscription (Maximize)",
                "cheap": "Cheap (Backup)",
                "free": "Free (Fallback)",
                "features": "Features",
                "smartRouting": "Smart Routing",
                "combos": "Combos & Fallback",
                "quotaTracking": "Quota Tracking",
                "integration": "Integration",
                "claudeCode": "Claude Code",
                "codex": "OpenAI Codex",
                "cursor": "Cursor",
                "cline": "Cline",
                "roo": "Roo",
                "continue": "Continue",
                "otherTools": "Other Tools",
                "deployment": "Deployment",
                "localhost": "Localhost",
                "cloud": "Cloud (VPS/Docker)",
                "help": "Help",
                "troubleshooting": "Troubleshooting",
                "faq": "FAQ",
                "goToApp": "Go to App",
                "selectLanguage": "Select Language",
                "onThisPage": "On this page"
            },
            "vi": {
                "gettingStarted": "Bắt đầu",
                "introduction": "Giới thiệu",
                "quickStart": "Bắt đầu nhanh",
                "installation": "Cài đặt",
                "providers": "Nhà cung cấp",
                "subscription": "Subscription (Tối đa hóa)",
                "cheap": "Giá rẻ (Dự phòng)",
                "free": "Miễn phí (Phương án cuối)",
                "features": "Tính năng",
                "smartRouting": "Định tuyến thông minh",
                "combos": "Combo & Fallback",
                "quotaTracking": "Theo dõi Quota",
                "integration": "Tích hợp",
                "claudeCode": "Claude Code",
                "codex": "OpenAI Codex",
                "cursor": "Cursor",
                "cline": "Cline",
                "roo": "Roo",
                "continue": "Continue",
                "otherTools": "Công cụ khác",
                "deployment": "Triển khai",
                "localhost": "Localhost",
                "cloud": "Cloud (VPS/Docker)",
                "help": "Trợ giúp",
                "troubleshooting": "Khắc phục sự cố",
                "faq": "Câu hỏi thường gặp",
                "goToApp": "Vào ứng dụng",
                "selectLanguage": "Chọn ngôn ngữ",
                "onThisPage": "Trên trang này"
            },
            "zh-CN": {
                "gettingStarted": "开始使用",
                "introduction": "简介",
                "quickStart": "快速开始",
                "installation": "安装",
                "providers": "提供商",
                "subscription": "订阅 (最大化)",
                "cheap": "低价 (备用)",
                "free": "免费 (兜底)",
                "features": "功能",
                "smartRouting": "智能路由",
                "combos": "组合与回退",
                "quotaTracking": "配额跟踪",
                "integration": "集成",
                "claudeCode": "Claude Code",
                "codex": "OpenAI Codex",
                "cursor": "Cursor",
                "cline": "Cline",
                "roo": "Roo",
                "continue": "Continue",
                "otherTools": "其他工具",
                "deployment": "部署",
                "localhost": "本地",
                "cloud": "云端 (VPS/Docker)",
                "help": "帮助",
                "troubleshooting": "故障排查",
                "faq": "常见问题",
                "goToApp": "前往应用",
                "selectLanguage": "选择语言",
                "onThisPage": "本页内容"
            },
            "es": {
                "gettingStarted": "Comenzar",
                "introduction": "Introducción",
                "quickStart": "Inicio rápido",
                "installation": "Instalación",
                "providers": "Proveedores",
                "subscription": "Suscripción (Maximizar)",
                "cheap": "Económico (Respaldo)",
                "free": "Gratis (Alternativa)",
                "features": "Funciones",
                "smartRouting": "Enrutamiento inteligente",
                "combos": "Combos y Fallback",
                "quotaTracking": "Seguimiento de cuota",
                "integration": "Integración",
                "claudeCode": "Claude Code",
                "codex": "OpenAI Codex",
                "cursor": "Cursor",
                "cline": "Cline",
                "roo": "Roo",
                "continue": "Continue",
                "otherTools": "Otras herramientas",
                "deployment": "Despliegue",
                "localhost": "Localhost",
                "cloud": "Nube (VPS/Docker)",
                "help": "Ayuda",
                "troubleshooting": "Solución de problemas",
                "faq": "Preguntas frecuentes",
                "goToApp": "Ir a la app",
                "selectLanguage": "Seleccionar idioma",
                "onThisPage": "En esta página"
            },
            "ja": {
                "gettingStarted": "はじめに",
                "introduction": "概要",
                "quickStart": "クイックスタート",
                "installation": "インストール",
                "providers": "プロバイダー",
                "subscription": "サブスクリプション (最大化)",
                "cheap": "格安 (バックアップ)",
                "free": "無料 (フォールバック)",
                "features": "機能",
                "smartRouting": "スマートルーティング",
                "combos": "コンボとフォールバック",
                "quotaTracking": "クォータ追跡",
                "integration": "連携",
                "claudeCode": "Claude Code",
                "codex": "OpenAI Codex",
                "cursor": "Cursor",
                "cline": "Cline",
                "roo": "Roo",
                "continue": "Continue",
                "otherTools": "その他のツール",
                "deployment": "デプロイ",
                "localhost": "ローカル",
                "cloud": "クラウド (VPS/Docker)",
                "help": "ヘルプ",
                "troubleshooting": "トラブルシューティング",
                "faq": "よくある質問",
                "goToApp": "アプリへ",
                "selectLanguage": "言語を選択",
                "onThisPage": "このページ"
            }
        })
    })
}

// ---------------------------------------------------------------------------
// JS semantics helpers
// ---------------------------------------------------------------------------

fn is_undefined(v: &Value) -> bool {
    v.as_object()
        .is_some_and(|o| o.len() == 1 && o.get("$undefined") == Some(&Value::Bool(true)))
}

/// JS `ToString` for the elements of `Array.prototype.join`/template use:
/// null and undefined become "", objects "[object Object]" (markers excepted).
fn elem_to_string(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::Bool(b) => b.to_string(),
        Value::Number(_) => js_values::js::as_number(v)
            .map(js_values::js::number_to_string)
            .unwrap_or_default(),
        Value::String(s) => s.clone(),
        Value::Array(a) => a.iter().map(elem_to_string).collect::<Vec<_>>().join(","),
        Value::Object(o) => {
            if is_undefined(v) {
                String::new()
            } else if let Some(units) = js_values::js::string_units(v) {
                String::from_utf16_lossy(&units)
            } else if o.len() == 1 {
                if let Some(n) = js_values::js::as_number(v) {
                    js_values::js::number_to_string(n)
                } else {
                    "[object Object]".to_string()
                }
            } else {
                "[object Object]".to_string()
            }
        }
    }
}

/// JS `ToPropertyKey` for `obj[key]` bracket access (hint-string ToPrimitive).
fn prop_key(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(_) => js_values::js::as_number(v)
            .map(js_values::js::number_to_string)
            .unwrap_or_default(),
        Value::Bool(b) => b.to_string(),
        Value::Null => "null".to_string(),
        Value::Array(a) => a.iter().map(elem_to_string).collect::<Vec<_>>().join(","),
        Value::Object(o) => {
            if is_undefined(v) {
                "undefined".to_string()
            } else if let Some(units) = js_values::js::string_units(v) {
                String::from_utf16_lossy(&units)
            } else if o.len() == 1 {
                if let Some(n) = js_values::js::as_number(v) {
                    js_values::js::number_to_string(n)
                } else {
                    "[object Object]".to_string()
                }
            } else {
                "[object Object]".to_string()
            }
        }
    }
}

/// JS truthiness (`||`, `&&`, `!`).
fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(_) => js_values::js::as_number(v).is_some_and(|n| n != 0.0 && !n.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Object(_) => !is_undefined(v),
        Value::Array(_) => true,
    }
}

/// `LANG_CODES.includes(code)`: `Array.prototype.includes` uses SameValueZero —
/// no coercion, only an actual string equal to a code matches.
fn strict_string_eq(v: &Value, s: &str) -> bool {
    match v {
        Value::String(x) => x == s,
        Value::Object(_) => js_values::js::string_units(v)
            .is_some_and(|u| u == s.encode_utf16().collect::<Vec<u16>>()),
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// Ports
// ---------------------------------------------------------------------------

/// Port of `t` (`gitbook/constants/docsConfig.js:217`).
pub fn t(lang: serde_json::Value, key: serde_json::Value) -> Result<serde_json::Value, String> {
    let tr = translations();
    let lang_key = prop_key(&lang);
    let key_key = prop_key(&key);

    // TRANSLATIONS[lang]?.[key]
    let first = tr
        .get(&lang_key)
        .filter(|v| !v.is_null() && !is_undefined(v))
        .and_then(|o| o.get(&key_key));
    if first.is_some_and(js_truthy) {
        // SAFETY-free: first is Option<&Value>; clone the matched value.
        return Ok(first.cloned().unwrap_or(Value::Null));
    }

    // TRANSLATIONS[DEFAULT_LANG][key]
    let fallback = tr.get(DEFAULT_LANG).and_then(|o| o.get(&key_key));
    if fallback.is_some_and(js_truthy) {
        return Ok(fallback.cloned().unwrap_or(Value::Null));
    }

    Ok(key)
}

/// Port of `getNavigation` (`gitbook/constants/docsConfig.js:222`).
pub fn get_navigation(lang: serde_json::Value) -> Result<serde_json::Value, String> {
    let nav = nav_structure();
    let sections = nav.as_array().cloned().unwrap_or_default();
    let mut out = Vec::with_capacity(sections.len());
    for section in &sections {
        let s_key = section.get("key").cloned().unwrap_or(Value::Null);
        let title = t(lang.clone(), s_key.clone())?;
        let items = section
            .get("items")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut mapped = Vec::with_capacity(items.len());
        for item in &items {
            let i_key = item.get("key").cloned().unwrap_or(Value::Null);
            let slug = item.get("slug").cloned().unwrap_or(Value::Null);
            let i_title = t(lang.clone(), i_key.clone())?;
            let mut m = Map::new();
            m.insert("key".to_string(), i_key);
            m.insert("slug".to_string(), slug);
            m.insert("title".to_string(), i_title);
            mapped.push(Value::Object(m));
        }
        let mut m = Map::new();
        m.insert("key".to_string(), s_key);
        m.insert("title".to_string(), title);
        m.insert("items".to_string(), Value::Array(mapped));
        out.push(Value::Object(m));
    }
    Ok(Value::Array(out))
}

/// Port of `isValidLang` (`gitbook/constants/languages.js:13`).
pub fn is_valid_lang(code: serde_json::Value) -> Result<serde_json::Value, String> {
    let ok = lang_codes().iter().any(|c| strict_string_eq(&code, c));
    Ok(Value::Bool(ok))
}

/// Port of `getLanguage` (`gitbook/constants/languages.js:17`).
pub fn get_language(code: serde_json::Value) -> Result<serde_json::Value, String> {
    let langs = languages();
    let arr = langs.as_array().cloned().unwrap_or_default();
    let found = arr
        .iter()
        .find(|l| {
            l.get("code")
                .and_then(Value::as_str)
                .is_some_and(|c| strict_string_eq(&code, c))
        })
        .or_else(|| arr.first());
    Ok(found.cloned().unwrap_or(Value::Null))
}

// ===== `rust/gitbook-content` (micro-crate `gitbook-content`) =====
// Ported from `gitbook/lib/content.js` (lang fallback + slug-path
// shaping + filesystem reads/walk via `std::fs`).
// `isValidLang` itself is already ported in `rust/gitbook-constants`
// (`is_valid_lang`) — the verdict is provided by `valid_lang`.

/// `DEFAULT_LANG` (`gitbook/constants/languages.js:9`).
pub const DEFAULT_LANG: &str = "en";

/// `loadContent` lang resolution (`content.js:15`): invalid
/// `lang` falls back to the default. `lang` arrives as a JSON
/// value (JS `isValidLang(lang)` also go-false for non-strings via
/// the already-ported Rust helper).
pub fn resolve_lang(lang: &Value, valid_lang: bool) -> String {
    let cand = lang.as_str().unwrap_or("");
    if valid_lang && !cand.is_empty() {
        cand.to_string()
    } else {
        DEFAULT_LANG.to_string()
    }
}

/// Sort key for one slug entry (`content.js:34-35`): the
/// `/`-joined relative path with `.md` stripped, index excluded.
pub fn slug_of(relative_path: &str) -> Option<Vec<String>> {
    if relative_path == "index.md" {
        return None;
    }
    let stripped = relative_path.strip_suffix(".md")?;
    Some(stripped.split('/').map(str::to_string).collect())
}

/// `getAllSlugs` ordering shape (`content.js:21-42`) over
/// already-walked relative paths: directories recurse in readdir
/// order — the caller keeps that order; here we preserve input
/// order, drop non-`.md`/`index.md`, and split on `/`.
pub fn slugs_from(relative_paths: &[String]) -> Vec<Value> {
    relative_paths
        .iter()
        .filter_map(|p| slug_of(p))
        .map(|parts| json!(parts))
        .collect()
}

/// `loadContent` slug normalisation (`content.js:16`): array
/// slugs join with `/`, string slugs pass through.
pub fn slug_path(slug: &Value) -> String {
    match slug {
        Value::Array(a) => a
            .iter()
            .map(|v| v.as_str().unwrap_or(""))
            .collect::<Vec<_>>()
            .join("/"),
        Value::String(s) => s.clone(),
        _ => String::new(),
    }
}

/// Lexically confine `slug` under `lang_dir`: split on `/` (and `\`
/// on Windows), drop `.`/empty parts, resolve `..` by popping, and
/// refuse anything that escapes. The `<slug>.md` name is appended as
/// a single component. Returns `None` when the result escapes.
fn confined_md_path(lang_dir: &std::path::Path, slug: &str) -> Option<std::path::PathBuf> {
    let mut parts: Vec<&str> = Vec::new();
    for part in slug.split('/') {
        let part = if cfg!(windows) {
            part.rsplit('\\').next().unwrap_or(part)
        } else {
            part
        };
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            p => parts.push(p),
        }
    }
    let mut path = lang_dir.to_path_buf();
    for p in &parts {
        path.push(p);
    }
    let file_name = format!("{}.md", parts.last().copied().unwrap_or("index"));
    if parts.is_empty() {
        path.push("index.md");
    } else {
        path.set_file_name(file_name);
    }
    Some(path)
}

/// Default content root (`content.js:5`): `cwd()/content`.
fn content_root() -> std::path::PathBuf {
    std::env::current_dir().unwrap_or_default().join("content")
}

/// Port of `loadContent` (`content.js:14`) against an explicit root:
/// resolve lang via `resolve_lang` + `is_valid_lang_typed`, slug
/// defaults to `index`, try `<root>/<lang>/<slug>.md` then the
/// default-lang fallback (confined the same way). Missing (or
/// escaping) files yield `Ok(Value::Null)`.
pub fn load_content_with_root(
    root: &std::path::Path,
    lang: Value,
    slug: Option<String>,
) -> Result<Value, String> {
    let safe = resolve_lang(&lang, is_valid_lang_typed(&lang));
    let slug_path = slug.unwrap_or_else(|| "index".to_string());
    let try_read = |lang_dir: &str| -> Option<String> {
        let path = confined_md_path(&root.join(lang_dir), &slug_path)?;
        std::fs::read_to_string(path).ok()
    };
    // ponytail: `||` semantics — an empty primary file falls through
    // to the fallback, matching the JS `a || b` chain.
    match try_read(&safe).filter(|s| !s.is_empty()) {
        Some(text) => Ok(Value::String(text)),
        None => Ok(try_read(DEFAULT_LANG).map_or(Value::Null, Value::String)),
    }
}

/// Port of `loadContent` (`content.js:14`) against `cwd()/content`.
pub fn load_content(lang: Value, slug: Option<String>) -> Result<Value, String> {
    load_content_with_root(&content_root(), lang, slug)
}

/// Recursive walk for `getAllSlugs` (`content.js:25`): `read_dir`
/// iteration order, recursing into directories as encountered,
/// collecting `.md` files that are not `index.md` as path segments.
fn walk_slugs(dir: &std::path::Path, segments: &[String], out: &mut Vec<Value>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        let full = entry.path();
        let Ok(ft) = entry.file_type() else { continue };
        let name = entry.file_name().to_string_lossy().into_owned();
        if ft.is_dir() {
            let mut next = segments.to_vec();
            next.push(name);
            walk_slugs(&full, &next, out);
        } else if ft.is_file() && name.ends_with(".md") && name != "index.md" {
            let mut parts = segments.to_vec();
            parts.push(name.trim_end_matches(".md").to_string());
            out.push(json!(parts));
        }
    }
}

/// Port of `getAllSlugs` (`content.js:21`) against an explicit root:
/// missing `lang` dir yields an empty array. `lang` is used verbatim
/// (the JS default parameter only applies when omitted).
pub fn get_all_slugs_with_root(
    root: &std::path::Path,
    lang: Option<Value>,
) -> Result<Value, String> {
    let lang = match &lang {
        Some(v) => v.as_str().unwrap_or(DEFAULT_LANG).to_string(),
        None => DEFAULT_LANG.to_string(),
    };
    let base_dir = root.join(&lang);
    if !base_dir.is_dir() {
        return Ok(Value::Array(Vec::new()));
    }
    let mut out = Vec::new();
    walk_slugs(&base_dir, &[], &mut out);
    Ok(Value::Array(out))
}

/// Port of `getAllSlugs` (`content.js:21`) against `cwd()/content`.
pub fn get_all_slugs(lang: Option<Value>) -> Result<Value, String> {
    get_all_slugs_with_root(&content_root(), lang)
}

// ===== typed API from `rust/gitbook-constants/src/lib.rs` (real-Rust port) =====
use serde::Serialize;

/// One entry of the JS `LANGUAGES` const (`languages.js`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Language {
    pub code: &'static str,
    pub name: &'static str,
    pub native: &'static str,
    pub flag: &'static str,
}

/// The JS `LANGUAGES` const (`languages.js`).
pub const LANGUAGES: &[Language] = &[
    Language {
        code: "en",
        name: "English",
        native: "English",
        flag: "🇺🇸",
    },
    Language {
        code: "vi",
        name: "Vietnamese",
        native: "Tiếng Việt",
        flag: "🇻🇳",
    },
    Language {
        code: "zh-CN",
        name: "Chinese (Simplified)",
        native: "简体中文",
        flag: "🇨🇳",
    },
    Language {
        code: "es",
        name: "Spanish",
        native: "Español",
        flag: "🇪🇸",
    },
    Language {
        code: "ja",
        name: "Japanese",
        native: "日本語",
        flag: "🇯🇵",
    },
];

// ---------------------------------------------------------------------------
// JS semantics helpers (plain-JSON subset; marker helpers kept for parity)
// ---------------------------------------------------------------------------

fn gbc_is_undefined(v: &Value) -> bool {
    v.as_object()
        .is_some_and(|o| o.len() == 1 && o.get("$undefined") == Some(&Value::Bool(true)))
}

/// Approximation of JS `String(number)` — see divergences.
fn gbc_js_number_to_string(n: f64) -> String {
    if n.is_nan() {
        return "NaN".to_string();
    }
    if n.is_infinite() {
        return if n > 0.0 {
            "Infinity".into()
        } else {
            "-Infinity".into()
        };
    }
    if n == n.trunc() && n.abs() < 1e21 {
        format!("{n:.0}")
    } else {
        format!("{n}")
    }
}

/// `v` as a JS number (`$num` marker or plain number).
fn gbc_as_number(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::Object(o) if o.len() == 1 => o.get("$num").and_then(|x| x.as_f64()),
        _ => None,
    }
}

/// JS `ToString` for `Array.prototype.join`/template elements:
/// null/undefined → "", objects → "[object Object]" (markers excepted).
fn gbc_elem_to_string(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::Bool(b) => b.to_string(),
        Value::Number(_) => gbc_as_number(v)
            .map(gbc_js_number_to_string)
            .unwrap_or_default(),
        Value::String(s) => s.clone(),
        Value::Array(a) => a
            .iter()
            .map(gbc_elem_to_string)
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(o) => {
            if gbc_is_undefined(v) {
                String::new()
            } else if let Some(Value::String(s)) = (o.len() == 1).then(|| o.get("$utf16")).flatten()
            {
                s.clone()
            } else if o.len() == 1 {
                if let Some(n) = gbc_as_number(v) {
                    gbc_js_number_to_string(n)
                } else {
                    "[object Object]".to_string()
                }
            } else {
                "[object Object]".to_string()
            }
        }
    }
}

/// JS `ToPropertyKey` for `obj[key]` bracket access (hint-string
/// ToPrimitive).
fn gbc_prop_key(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(_) => gbc_as_number(v)
            .map(gbc_js_number_to_string)
            .unwrap_or_default(),
        Value::Bool(b) => b.to_string(),
        Value::Null => "null".to_string(),
        Value::Array(a) => a
            .iter()
            .map(gbc_elem_to_string)
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(o) => {
            if gbc_is_undefined(v) {
                "undefined".to_string()
            } else if let Some(Value::String(s)) = (o.len() == 1).then(|| o.get("$utf16")).flatten()
            {
                s.clone()
            } else if o.len() == 1 {
                if let Some(n) = gbc_as_number(v) {
                    gbc_js_number_to_string(n)
                } else {
                    "[object Object]".to_string()
                }
            } else {
                "[object Object]".to_string()
            }
        }
    }
}

/// Strict string equality (`Array.prototype.includes` /
/// `SameValueZero`): only an actual string (or `$utf16` marker) equal
/// to `s` matches — no coercion.
fn gbc_strict_string_eq(v: &Value, s: &str) -> bool {
    match v {
        Value::String(x) => x == s,
        Value::Object(o) if o.len() == 1 => o
            .get("$utf16")
            .and_then(Value::as_str)
            .is_some_and(|u| u == s),
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// Typed API
// ---------------------------------------------------------------------------

/// Port of `t` (`gitbook/constants/docsConfig.js:217`).
///
/// `TRANSLATIONS[lang]?.[key] || TRANSLATIONS[DEFAULT_LANG][key] || key`.
/// Returns the matched translation, else the *original* `key` argument
/// (which may be any JSON value — hence `Value`).
pub fn t_typed(lang: &Value, key: &Value) -> Value {
    let tr = translations();
    let lang_key = gbc_prop_key(lang);
    let key_key = gbc_prop_key(key);

    // TRANSLATIONS[lang]?.[key]
    let first = tr
        .get(&lang_key)
        .filter(|v| !v.is_null() && !gbc_is_undefined(v))
        .and_then(|o| o.get(&key_key));
    if first.is_some_and(js_truthy) {
        return first.cloned().unwrap_or(Value::Null);
    }

    // TRANSLATIONS[DEFAULT_LANG][key]
    let fallback = tr.get(DEFAULT_LANG).and_then(|o| o.get(&key_key));
    if fallback.is_some_and(js_truthy) {
        return fallback.cloned().unwrap_or(Value::Null);
    }

    key.clone()
}

/// One item of a localized nav section.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NavItem {
    pub key: String,
    pub slug: String,
    pub title: String,
}

/// One section of the localized nav tree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NavSection {
    pub key: String,
    pub title: String,
    pub items: Vec<NavItem>,
}

/// Port of `getNavigation` (`gitbook/constants/docsConfig.js:222`):
/// `NAV_STRUCTURE.map(section => ({ key, title: t_typed(lang, key), items:
/// items.map(item => ({ key, slug, title: t_typed(lang, key) })) }))`.
pub fn get_navigation_typed(lang: &Value) -> Vec<NavSection> {
    let nav = nav_structure();
    let sections = nav.as_array().cloned().unwrap_or_default();
    let mut out = Vec::with_capacity(sections.len());
    for section in &sections {
        let s_key = section.get("key").cloned().unwrap_or(Value::Null);
        let title = title_of(t_typed(lang, &s_key));
        let items = section
            .get("items")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut mapped = Vec::with_capacity(items.len());
        for item in &items {
            let i_key = item.get("key").cloned().unwrap_or(Value::Null);
            let slug = item
                .get("slug")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let i_title = title_of(t_typed(lang, &i_key));
            mapped.push(NavItem {
                key: gbc_prop_key(&i_key),
                slug,
                title: i_title,
            });
        }
        out.push(NavSection {
            key: gbc_prop_key(&s_key),
            title,
            items: mapped,
        });
    }
    out
}

/// `t_typed()` results for nav keys are always strings in practice (the keys
/// are string literals); coerce defensively via `ToPropertyKey`.
fn title_of(v: Value) -> String {
    match v {
        Value::String(s) => s,
        other => gbc_prop_key(&other),
    }
}

/// Port of `isValidLang` (`gitbook/constants/languages.js:13`):
/// `LANG_CODES.includes(code)` — strict string equality, no coercion.
pub fn is_valid_lang_typed(code: &Value) -> bool {
    LANGUAGES.iter().any(|l| gbc_strict_string_eq(code, l.code))
}

/// Port of `getLanguage` (`gitbook/constants/languages.js:17`): the
/// matching `LANGUAGES` entry, or the first (`en`) entry as fallback.
pub fn get_language_typed(code: &Value) -> Language {
    LANGUAGES
        .iter()
        .find(|l| gbc_strict_string_eq(code, l.code))
        .or_else(|| LANGUAGES.first())
        .copied()
        .unwrap_or(Language {
            code: DEFAULT_LANG,
            name: "English",
            native: "English",
            flag: "🇺🇸",
        })
}
