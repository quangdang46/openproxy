//! Precise-501 media transports: google-tts, edge-tts,
//! local-device TTS, comfyui images, veoaifree-web image/video.
//!
//! Oracle sources:
//! - `js/9router/open-sse/handlers/ttsProviders/googleTts.js`
//!   (Translate batchexecute RPC `jQ1olc`, token scrape, no auth)
//! - `js/9router/open-sse/handlers/ttsProviders/edgeTts.js`
//!   (Bing translator token scrape + `tfettts` SSML form POST — the
//!   oracle is plain HTTP, *not* the Microsoft speech WebSocket)
//! - `js/9router/open-sse/handlers/ttsProviders/localDevice.js`
//!   (macOS `say` / Windows SAPI subprocess + ffmpeg)
//! - `js/9router/open-sse/handlers/imageProviders/comfyui.js`
//!   (oracle is a placeholder stub; the real ComfyUI HTTP protocol
//!   `/prompt` → `/history/{id}` → `/view` is implemented here)
//! - `js/9router/open-sse/executors/veoaifree-web.js`
//!   (WordPress admin-ajax nonce + poll + artifact download)
//!
//! Every async entry point takes a `base_url_override` seam (the
//! per-connection `providerSpecificData.baseUrl` knob the server
//! already honours for catalog providers) so loopback mocks can
//! exercise the full wire shape without live accounts.

#![forbid(unsafe_code)]

use base64::Engine as _;
use openproxy_core::upstream_body::{
    MAX_UPSTREAM_BODY_BYTES, MAX_UPSTREAM_MEDIA_BYTES, read_body_capped, read_json_capped,
    read_text_capped,
};
use serde_json::{Value, json};
use std::time::Duration;

/// Transport failure with the HTTP status the server should surface.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransportError {
    pub status: u16,
    pub message: String,
}

impl TransportError {
    pub fn new(status: u16, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }
    fn upstream(message: impl Into<String>) -> Self {
        Self::new(502, message)
    }
}

impl std::fmt::Display for TransportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "[{}] {}", self.status, self.message)
    }
}
impl std::error::Error for TransportError {}

pub type TransportResult<T> = Result<T, TransportError>;

/// Cap on one decompressed upstream frame (cursor Connect /
/// AgentService, windsurf gRPC-web). Frame payloads are single
/// chat chunks, so 32 MiB — the same bound as the devin ACP line
/// cap in `precise_ide` — is far above any legitimate frame while
/// stopping a hostile or compromised upstream from amplifying a
/// small gzip frame into an unbounded allocation (zip bomb).
pub(crate) const MAX_DECOMPRESSED_FRAME_BYTES: u64 = 32 * 1024 * 1024;

/// `read_to_end` for a decompression reader, failing with
/// `InvalidData` once the output exceeds `cap` bytes instead of
/// allocating without bound. Reads at most `cap + 1` bytes, so
/// the transient allocation is bounded by the cap too.
pub(crate) fn read_decompressed_capped<R: std::io::Read>(
    reader: R,
    cap: u64,
) -> std::io::Result<Vec<u8>> {
    use std::io::Read as _;
    let mut out = Vec::new();
    reader.take(cap.saturating_add(1)).read_to_end(&mut out)?;
    if out.len() as u64 > cap {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("decompressed frame exceeds {cap} bytes"),
        ));
    }
    Ok(out)
}

/// Oracle `ttsProviders/_base.js` UA.
pub const TTS_UA: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/146.0.0.0 Safari/537.36";

fn form_encode(pairs: &[(&str, &str)]) -> String {
    url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(pairs.iter().copied())
        .finish()
}

fn client() -> TransportResult<reqwest::Client> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(120))
        .build()
        .map_err(|e| TransportError::upstream(e.to_string()))
}

fn b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

// ---------------------------------------------------------------------------
// google-tts
// ---------------------------------------------------------------------------

pub const GOOGLE_TTS_BASE: &str = "https://translate.google.com";

/// Scraped Translate web token (`FdrFJe` = f.sid, `cfb2h` = bl).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoogleTtsToken {
    pub f_sid: String,
    pub bl: String,
}

/// `html.match(/"FdrFJe":"(.*?)"/)` + `/"cfb2h":"(.*?)"/`.
pub fn parse_google_tts_token(html: &str) -> Option<GoogleTtsToken> {
    let grab = |key: &str| -> Option<String> {
        let needle = format!("\"{key}\":\"");
        let start = html.find(&needle)? + needle.len();
        let rest = &html[start..];
        let end = rest.find('"')?;
        Some(rest[..end].to_string())
    };
    Some(GoogleTtsToken {
        f_sid: grab("FdrFJe")?,
        bl: grab("cfb2h")?,
    })
}

/// Oracle text cleanup: `[@^*()\/\-_+=><"'“”]` → space, `", "` → `". "`.
pub fn google_tts_clean_text(text: &str) -> String {
    let cleaned: String = text
        .chars()
        .map(|c| {
            if matches!(
                c,
                '@' | '^'
                    | '*'
                    | '('
                    | ')'
                    | '\\'
                    | '/'
                    | '-'
                    | '_'
                    | '+'
                    | '='
                    | '>'
                    | '<'
                    | '"'
                    | '\''
                    | '\u{201c}'
                    | '\u{201d}'
                    | '\u{3010}'
                    | '\u{3011}'
            ) {
                ' '
            } else {
                c
            }
        })
        .collect();
    cleaned.replace(", ", ". ")
}

/// Split long input for batchexecute (the oracle sends one request;
/// Translate rejects very long payloads, so chunk on sentence/space
/// boundaries at `max_chars`, default 200 — short text stays a
/// single oracle-identical request).
pub fn google_tts_chunks(text: &str, max_chars: usize) -> Vec<String> {
    let max = max_chars.max(20);
    let mut chunks = Vec::new();
    let mut rest = text.trim();
    while rest.chars().count() > max {
        let window: String = rest.chars().take(max).collect();
        let cut = window
            .rfind(". ")
            .map(|i| i + 1)
            .or_else(|| window.rfind(' '))
            .unwrap_or(window.len());
        let (head, tail) = rest.split_at(cut);
        if !head.trim().is_empty() {
            chunks.push(head.trim().to_string());
        }
        rest = tail.trim_start();
    }
    if !rest.is_empty() {
        chunks.push(rest.to_string());
    }
    chunks
}

/// Build the batchexecute URL + form body for one chunk.
pub fn google_tts_request(
    base: &str,
    token: &GoogleTtsToken,
    text: &str,
    lang: &str,
    req_id: u64,
) -> (String, String) {
    let query = form_encode(&[
        ("rpcids", "jQ1olc"),
        ("f.sid", &token.f_sid),
        ("bl", &token.bl),
        ("hl", lang),
        ("soc-app", "1"),
        ("soc-platform", "1"),
        ("soc-device", "1"),
        ("_reqid", &req_id.to_string()),
        ("rt", "c"),
    ]);
    let payload = json!([text, lang, null, "undefined", [0]]);
    let freq = json!([[["jQ1olc", payload.to_string(), null, "generic"]]]);
    let body = form_encode(&[("f.req", &freq.to_string())]);
    (
        format!(
            "{}/_/TranslateWebserverUi/data/batchexecute?{query}",
            base.trim_end_matches('/')
        ),
        body,
    )
}

/// Oracle response parse: line 4 (index 3) is JSON, `[0][2]` is a
/// JSON string whose `[0]` is the base64 MP3.
pub fn parse_google_tts_response(data: &str) -> TransportResult<String> {
    let line = data
        .lines()
        .nth(3)
        .ok_or_else(|| TransportError::upstream("Google TTS returned empty audio"))?;
    let split: Value = openproxy_core::json_depth::parse_guarded_json_str(line)
        .map_err(|e| TransportError::upstream(format!("Google TTS parse failed: {e}")))?;
    let inner = split
        .get(0)
        .and_then(|v| v.get(2))
        .and_then(Value::as_str)
        .ok_or_else(|| TransportError::upstream("Google TTS returned empty audio"))?;
    let parsed: Value = openproxy_core::json_depth::parse_guarded_json_str(inner)
        .map_err(|e| TransportError::upstream(format!("Google TTS parse failed: {e}")))?;
    let base64 = parsed
        .get(0)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    if base64.len() < 100 {
        return Err(TransportError::upstream("Google TTS returned empty audio"));
    }
    Ok(base64)
}

/// Synthesize via Google Translate TTS. `model` is the language code
/// (oracle: `model || "en"`). Returns `{base64, format:"mp3"}` shape
/// as `(base64, "mp3")`; multi-chunk audio is MP3-frame concatenated.
pub async fn google_tts_synthesize(
    text: &str,
    lang: Option<&str>,
    base_url_override: Option<&str>,
) -> TransportResult<(String, &'static str)> {
    let base = base_url_override.unwrap_or(GOOGLE_TTS_BASE);
    let lang = lang.filter(|l| !l.is_empty()).unwrap_or("en");
    let http = client()?;
    let res = http
        .get(format!("{}/", base.trim_end_matches('/')))
        .header("User-Agent", TTS_UA)
        .send()
        .await
        .map_err(|e| TransportError::upstream(e.to_string()))?;
    if !res.status().is_success() {
        return Err(TransportError::upstream(format!(
            "Google translate fetch failed: {}",
            res.status().as_u16()
        )));
    }
    let html = read_text_capped(res, MAX_UPSTREAM_BODY_BYTES)
        .await
        .map_err(|e| TransportError::upstream(e.to_string()))?;
    let token = parse_google_tts_token(&html)
        .ok_or_else(|| TransportError::upstream("Failed to parse Google token"))?;

    let clean = google_tts_clean_text(text);
    let chunks = google_tts_chunks(&clean, 200);
    if chunks.is_empty() {
        return Err(TransportError::new(400, "Google TTS: empty text"));
    }
    let mut audio: Vec<u8> = Vec::new();
    for (i, chunk) in chunks.iter().enumerate() {
        let req_id = ((i as u64 + 1) * 100_000) + 5_000;
        let (url, body) = google_tts_request(base, &token, chunk, lang, req_id);
        let res = http
            .post(&url)
            .header("Content-Type", "application/x-www-form-urlencoded")
            .header("Referer", format!("{}/", base.trim_end_matches('/')))
            .body(body)
            .send()
            .await
            .map_err(|e| TransportError::upstream(e.to_string()))?;
        if !res.status().is_success() {
            return Err(TransportError::upstream(format!(
                "Google TTS failed: {}",
                res.status().as_u16()
            )));
        }
        let data = read_text_capped(res, MAX_UPSTREAM_BODY_BYTES)
            .await
            .map_err(|e| TransportError::upstream(e.to_string()))?;
        let part = parse_google_tts_response(&data)?;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(part.as_bytes())
            .map_err(|e| TransportError::upstream(format!("Google TTS base64: {e}")))?;
        audio.extend_from_slice(&bytes);
    }
    Ok((b64(&audio), "mp3"))
}

// ---------------------------------------------------------------------------
// edge-tts (Bing translator HTTP SSML — oracle edgeTts.js)
// ---------------------------------------------------------------------------

pub const EDGE_TTS_BASE: &str = "https://www.bing.com";
pub const EDGE_TTS_VOICES_URL: &str = "https://speech.platform.bing.com/consumer/speech/synthesize/readaloud/voices/list?trustedclienttoken=6A5AA1D4EAFF4E9FB37E23D68491D6F4";
pub const EDGE_TTS_DEFAULT_VOICE: &str = "vi-VN-HoaiMyNeural";

/// Scraped Bing abuse-prevention token + cookie jar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EdgeTtsToken {
    pub key: String,
    pub token: String,
    pub cookie: String,
}

/// `params_AbusePreventionHelper = [key,"token",...]`.
pub fn parse_edge_tts_token(html: &str, cookie: String) -> Option<EdgeTtsToken> {
    let marker = "params_AbusePreventionHelper";
    let at = html.find(marker)?;
    let rest = &html[at + marker.len()..];
    let open = rest.find('[')?;
    let inner = &rest[open + 1..];
    let mut parts = inner.splitn(3, ',');
    let key = parts.next()?.trim().to_string();
    let token = parts.next()?.trim().replace('"', "");
    if key.is_empty() || token.is_empty() {
        return None;
    }
    Some(EdgeTtsToken { key, token, cookie })
}

fn xml_escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Oracle SSML shape. Divergence: text is XML-escaped (oracle
/// interpolates raw, so `&`/`<` in input breaks its SSML).
pub fn edge_tts_ssml(text: &str, voice_id: &str) -> String {
    let parts: Vec<&str> = voice_id.split('-').collect();
    let xml_lang = parts.iter().take(2).copied().collect::<Vec<_>>().join("-");
    let gender = if voice_id.to_lowercase().contains("male") {
        "Male"
    } else {
        "Female"
    };
    format!(
        "<speak version='1.0' xml:lang='{xml_lang}'><voice xml:lang='{xml_lang}' xml:gender='{gender}' name='{voice_id}'><prosody rate='0.00%'>{}</prosody></voice></speak>",
        xml_escape(text)
    )
}

async fn edge_tts_fetch_token(http: &reqwest::Client, base: &str) -> TransportResult<EdgeTtsToken> {
    let res = http
        .get(format!("{}/translator", base.trim_end_matches('/')))
        .header("User-Agent", TTS_UA)
        .header("Accept-Language", "vi,en-US;q=0.9,en;q=0.8")
        .send()
        .await
        .map_err(|e| TransportError::upstream(e.to_string()))?;
    if !res.status().is_success() {
        return Err(TransportError::upstream(format!(
            "Bing translator fetch failed: {}",
            res.status().as_u16()
        )));
    }
    let cookie = res
        .headers()
        .get_all(reqwest::header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .map(|c| c.split(';').next().unwrap_or("").trim().to_string())
        .filter(|c| !c.is_empty())
        .collect::<Vec<_>>()
        .join("; ");
    let html = read_text_capped(res, MAX_UPSTREAM_BODY_BYTES)
        .await
        .map_err(|e| TransportError::upstream(e.to_string()))?;
    parse_edge_tts_token(&html, cookie)
        .ok_or_else(|| TransportError::upstream("Failed to parse Bing token"))
}

async fn edge_tts_once(
    http: &reqwest::Client,
    base: &str,
    text: &str,
    voice_id: &str,
    token: &EdgeTtsToken,
) -> TransportResult<reqwest::Response> {
    let body = form_encode(&[
        ("ssml", &edge_tts_ssml(text, voice_id)),
        ("token", &token.token),
        ("key", &token.key),
    ]);
    let mut req = http
        .post(format!(
            "{}/tfettts?isVertical=1&&IG=1&IID=translator.5023&SFX=1",
            base.trim_end_matches('/')
        ))
        .header("Content-Type", "application/x-www-form-urlencoded")
        .header("Accept", "*/*")
        .header("Origin", base.trim_end_matches('/'))
        .header(
            "Referer",
            format!("{}/translator", base.trim_end_matches('/')),
        )
        .header("User-Agent", TTS_UA)
        .body(body);
    if !token.cookie.is_empty() {
        req = req.header("Cookie", &token.cookie);
    }
    req.send()
        .await
        .map_err(|e| TransportError::upstream(e.to_string()))
}

/// Synthesize via Bing/Edge TTS. `model` is the voice id (oracle
/// default `vi-VN-HoaiMyNeural`); 403/429 refreshes the token once.
pub async fn edge_tts_synthesize(
    text: &str,
    voice: Option<&str>,
    base_url_override: Option<&str>,
) -> TransportResult<(String, &'static str)> {
    let base = base_url_override.unwrap_or(EDGE_TTS_BASE);
    let voice_id = voice
        .filter(|v| !v.is_empty())
        .unwrap_or(EDGE_TTS_DEFAULT_VOICE);
    let http = client()?;
    let mut token = edge_tts_fetch_token(&http, base).await?;
    let mut res = edge_tts_once(&http, base, text, voice_id, &token).await?;
    if matches!(res.status().as_u16(), 429 | 403) {
        token = edge_tts_fetch_token(&http, base).await?;
        res = edge_tts_once(&http, base, text, voice_id, &token).await?;
    }
    if !res.status().is_success() {
        let status = res.status().as_u16();
        let body = read_text_capped(res, MAX_UPSTREAM_BODY_BYTES)
            .await
            .unwrap_or_default();
        return Err(TransportError::new(
            status,
            if body.is_empty() {
                format!("Bing TTS failed: {status}")
            } else {
                format!("Bing TTS failed: {status} - {body}")
            },
        ));
    }
    let buf = read_body_capped(res, MAX_UPSTREAM_MEDIA_BYTES)
        .await
        .map_err(|e| TransportError::upstream(e.to_string()))?;
    if buf.len() < 1024 {
        return Err(TransportError::upstream("Bing TTS returned empty audio"));
    }
    Ok((b64(&buf), "mp3"))
}

/// `fetchEdgeTtsVoices` — readaloud voice catalog (raw JSON array).
pub async fn edge_tts_voices(base_url_override: Option<&str>) -> TransportResult<Value> {
    let url = match base_url_override {
        Some(base) => format!(
            "{}/consumer/speech/synthesize/readaloud/voices/list?trustedclienttoken=6A5AA1D4EAFF4E9FB37E23D68491D6F4",
            base.trim_end_matches('/')
        ),
        None => EDGE_TTS_VOICES_URL.to_string(),
    };
    let res = client()?
        .get(&url)
        .header("User-Agent", TTS_UA)
        .send()
        .await
        .map_err(|e| TransportError::upstream(e.to_string()))?;
    if !res.status().is_success() {
        return Err(TransportError::upstream(format!(
            "Edge TTS voices fetch failed: {}",
            res.status().as_u16()
        )));
    }
    let bytes = read_body_capped(res, MAX_UPSTREAM_BODY_BYTES)
        .await
        .map_err(|e| TransportError::upstream(e.to_string()))?;
    openproxy_core::json_depth::parse_guarded_json_slice(&bytes).map_err(TransportError::upstream)
}

// ---------------------------------------------------------------------------
// local-device TTS (oracle localDevice.js)
// ---------------------------------------------------------------------------

/// One local voice row (`{id,name,locale,lang,country,gender}`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalVoice {
    pub id: String,
    pub name: String,
    pub locale: String,
    pub lang: String,
    pub country: String,
    pub gender: String,
}

/// Parse macOS `say -v?` output (oracle regex
/// `/^([^\s].*?)\s{2,}([a-z]{2}_[A-Z]{2})/`).
pub fn parse_mac_voices(stdout: &str) -> Vec<LocalVoice> {
    let mut voices = Vec::new();
    for line in stdout.lines() {
        let Some((name, rest)) = split_two_spaces(line) else {
            continue;
        };
        let locale = rest.trim_start();
        let bytes = locale.as_bytes();
        if bytes.len() < 5
            || !bytes[0].is_ascii_lowercase()
            || !bytes[1].is_ascii_lowercase()
            || bytes[2] != b'_'
            || !bytes[3].is_ascii_uppercase()
            || !bytes[4].is_ascii_uppercase()
        {
            continue;
        }
        let locale = &locale[..5];
        voices.push(LocalVoice {
            id: name.to_string(),
            name: name.to_string(),
            locale: locale.to_string(),
            lang: locale[..2].to_string(),
            country: locale[3..5].to_string(),
            gender: String::new(),
        });
    }
    voices
}

fn split_two_spaces(line: &str) -> Option<(&str, &str)> {
    if line.starts_with(char::is_whitespace) {
        return None;
    }
    let idx = line.find(" ")?;
    Some((line[..idx].trim_end(), &line[idx..]))
}

/// Parse Windows SAPI voice JSON (`[{Name,Culture,Gender}]` or one
/// object; Gender 1=Male, 2=Female).
pub fn parse_win_voices(raw: &str) -> Vec<LocalVoice> {
    let Ok(parsed) = openproxy_core::json_depth::parse_guarded_json_str(raw.trim()) else {
        return Vec::new();
    };
    let list: Vec<Value> = match parsed {
        Value::Array(items) => items,
        Value::Null => Vec::new(),
        other => vec![other],
    };
    list.iter()
        .filter_map(|v| {
            let name = v.get("Name")?.as_str()?.to_string();
            let culture = v
                .get("Culture")
                .and_then(Value::as_str)
                .unwrap_or("en-US")
                .to_string();
            let mut split = culture.splitn(2, '-');
            let lang = split.next().unwrap_or_default().to_string();
            let country = split.next().unwrap_or_default().to_string();
            let gender = match v.get("Gender") {
                Some(Value::Number(n)) if n.as_i64() == Some(1) => "Male",
                Some(Value::Number(n)) if n.as_i64() == Some(2) => "Female",
                Some(Value::String(s)) if s == "Male" || s == "Female" => {
                    if s == "Male" {
                        "Male"
                    } else {
                        "Female"
                    }
                }
                _ => "",
            };
            Some(LocalVoice {
                id: name.clone(),
                name,
                locale: culture.replacen('-', "_", 1),
                lang,
                country,
                gender: gender.to_string(),
            })
        })
        .collect()
}

/// Host speech command plan. `None` when no backend is available:
/// macOS `say` / Windows SAPI (oracle), or Linux espeak-ng/espeak
/// when installed (see `local_device_linux`;
/// the oracle spawns `say` on Linux and fails there).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocalTtsPlan {
    MacSay { voice: Option<String> },
    WinSapi { voice: Option<String> },
    LinuxEspeak { bin: String, voice: Option<String> },
}

pub fn local_tts_plan(voice: Option<&str>) -> Option<LocalTtsPlan> {
    let voice = voice.filter(|v| !v.is_empty()).map(str::to_string);
    if cfg!(target_os = "macos") {
        Some(LocalTtsPlan::MacSay { voice })
    } else if cfg!(target_os = "windows") {
        Some(LocalTtsPlan::WinSapi { voice })
    } else if cfg!(target_os = "linux") {
        crate::local_device_linux::linux_tts_bin()
            .map(|bin| LocalTtsPlan::LinuxEspeak { bin, voice })
    } else {
        None
    }
}

pub const LOCAL_DEVICE_UNSUPPORTED: &str = "local-device TTS requires macOS `say`, Windows SAPI, or Linux espeak-ng/espeak on the host (ttsProviders/localDevice.js); this host has none";

/// List local voices by spawning the host enumerator (oracle
/// `fetchLocalDeviceVoices`, `[]` on any failure).
pub fn local_device_voices() -> Vec<LocalVoice> {
    if cfg!(target_os = "macos") {
        match std::process::Command::new("say").args(["-v", "?"]).output() {
            Ok(out) => parse_mac_voices(&String::from_utf8_lossy(&out.stdout)),
            Err(_) => Vec::new(),
        }
    } else if cfg!(target_os = "windows") {
        let script = "Add-Type -AssemblyName System.Speech; $s = New-Object System.Speech.Synthesis.SpeechSynthesizer; $s.GetInstalledVoices() | ForEach-Object { $v = $_.VoiceInfo; [PSCustomObject]@{ Name=$v.Name; Culture=$v.Culture.Name; Gender=$v.Gender}} | ConvertTo-Json -Compress";
        match std::process::Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-WindowStyle",
                "Hidden",
                "-Command",
                script,
            ])
            .output()
        {
            Ok(out) => parse_win_voices(&String::from_utf8_lossy(&out.stdout)),
            Err(_) => Vec::new(),
        }
    } else if cfg!(target_os = "linux") {
        crate::local_device_linux::linux_voices()
    } else {
        Vec::new()
    }
}

/// Synthesize with the host synthesizer + ffmpeg → MP3 base64.
/// Synchronous subprocess work; callers should `spawn_blocking`.
/// Divergence: Windows uses real SAPI→WAV (oracle's
/// `synthesizeMacOrWin` spawns `say` on Windows too, which cannot
/// work there).
pub fn local_device_synthesize(
    text: &str,
    voice: Option<&str>,
) -> TransportResult<(String, &'static str)> {
    let Some(plan) = local_tts_plan(voice) else {
        return Err(TransportError::new(501, LOCAL_DEVICE_UNSUPPORTED));
    };
    if let LocalTtsPlan::LinuxEspeak { bin, voice } = &plan {
        return crate::local_device_linux::linux_synthesize_with_bin(bin, text, voice.as_deref());
    }
    let dir = std::env::temp_dir().join(format!("tts-{}", crate::entropy::random_uuid()));
    std::fs::create_dir_all(&dir).map_err(|e| TransportError::upstream(e.to_string()))?;
    let result = (|| {
        let raw_path = dir.join("out.raw");
        let mp3_path = dir.join("out.mp3");
        match &plan {
            LocalTtsPlan::MacSay { voice } => {
                let aiff = dir.join("out.aiff");
                let mut cmd = std::process::Command::new("say");
                if let Some(v) = voice {
                    cmd.args(["-v", v]);
                }
                let out = cmd
                    .arg("-o")
                    .arg(&aiff)
                    .arg(text)
                    .output()
                    .map_err(|e| TransportError::upstream(format!("say spawn failed: {e}")))?;
                if !out.status.success() {
                    return Err(TransportError::upstream(format!(
                        "say failed: {}",
                        String::from_utf8_lossy(&out.stderr)
                    )));
                }
                run_ffmpeg(&aiff, &mp3_path)?;
            }
            LocalTtsPlan::WinSapi { voice } => {
                let wav = dir.join("out.wav");
                let _ = raw_path;
                let esc = |s: &str| s.replace('\'', "''");
                let select = voice
                    .as_ref()
                    .map(|v| format!("$s.SelectVoice('{}'); ", esc(v)))
                    .unwrap_or_default();
                let script = format!(
                    "Add-Type -AssemblyName System.Speech; $s = New-Object System.Speech.Synthesis.SpeechSynthesizer; {select}$s.SetOutputToWaveFile('{}'); $s.Speak('{}'); $s.Dispose()",
                    esc(&wav.to_string_lossy()),
                    esc(text)
                );
                let out = std::process::Command::new("powershell.exe")
                    .args([
                        "-NoProfile",
                        "-NonInteractive",
                        "-WindowStyle",
                        "Hidden",
                        "-Command",
                        &script,
                    ])
                    .output()
                    .map_err(|e| {
                        TransportError::upstream(format!("powershell spawn failed: {e}"))
                    })?;
                if !out.status.success() {
                    return Err(TransportError::upstream(format!(
                        "SAPI failed: {}",
                        String::from_utf8_lossy(&out.stderr)
                    )));
                }
                run_ffmpeg(&wav, &mp3_path)?;
            }
            // Handled by the early return above.
            LocalTtsPlan::LinuxEspeak { .. } => unreachable!("linux plan returns early"),
        }
        let buf = std::fs::read(&mp3_path)
            .map_err(|e| TransportError::upstream(format!("local TTS output missing: {e}")))?;
        Ok((b64(&buf), "mp3"))
    })();
    let _ = std::fs::remove_dir_all(&dir);
    result
}

fn run_ffmpeg(input: &std::path::Path, output: &std::path::Path) -> TransportResult<()> {
    run_ffmpeg_to_mp3(input, output)
}

/// Shared ffmpeg → MP3 step (mac/win here, Linux in
/// `local_device_linux`).
pub(crate) fn run_ffmpeg_to_mp3(
    input: &std::path::Path,
    output: &std::path::Path,
) -> TransportResult<()> {
    let out = std::process::Command::new("ffmpeg")
        .args(["-y", "-i"])
        .arg(input)
        .args(["-codec:a", "libmp3lame", "-qscale:a", "4"])
        .arg(output)
        .output()
        .map_err(|e| TransportError::upstream(format!("ffmpeg spawn failed: {e}")))?;
    if !out.status.success() {
        return Err(TransportError::upstream(format!(
            "ffmpeg failed: {}",
            String::from_utf8_lossy(&out.stderr)
        )));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// comfyui (real ComfyUI HTTP protocol; oracle adapter is a stub)
// ---------------------------------------------------------------------------

pub const COMFYUI_DEFAULT_BASE: &str = "http://localhost:8188";

/// Default txt2img node graph. `model` picks the checkpoint name
/// (registry ids `flux-dev`/`sdxl` map to conventional filenames;
/// a caller-supplied `checkpoint` — e.g. from
/// `providerSpecificData.checkpoint` — wins, as does a full
/// caller-supplied `workflow` override at the transport layer).
pub fn comfyui_default_workflow(
    prompt: &str,
    model: Option<&str>,
    checkpoint: Option<&str>,
    width: u32,
    height: u32,
    seed: u64,
) -> Value {
    let ckpt = checkpoint
        .filter(|c| !c.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| match model {
            Some("flux-dev") => "flux1-dev.safetensors".to_string(),
            Some("sdxl") | None => "sd_xl_base_1.0.safetensors".to_string(),
            Some(other) => other.to_string(),
        });
    json!({
    "3": {"class_type": "KSampler", "inputs": {
    "seed": seed, "steps": 20, "cfg": 7.0,
    "sampler_name": "euler", "scheduler": "normal", "denoise": 1.0,
    "model": ["4", 0], "positive": ["6", 0],
    "negative": ["7", 0], "latent_image": ["5", 0]}},
    "4": {"class_type": "CheckpointLoaderSimple", "inputs": {"ckpt_name": ckpt}},
    "5": {"class_type": "EmptyLatentImage", "inputs": {
    "width": width, "height": height, "batch_size": 1}},
    "6": {"class_type": "CLIPTextEncode", "inputs": {
    "text": prompt, "clip": ["4", 1]}},
    "7": {"class_type": "CLIPTextEncode", "inputs": {
    "text": "", "clip": ["4", 1]}},
    "8": {"class_type": "VAEDecode", "inputs": {
    "samples": ["3", 0], "vae": ["4", 2]}},
    "9": {"class_type": "SaveImage", "inputs": {
    "filename_prefix": "openproxy", "images": ["8", 0]}}
    })
}

/// Extract `outputs.*.images[]` descriptors from a `/history/{id}`
/// entry. Empty while the job is still queued/running.
pub fn comfyui_history_images(history: &Value, prompt_id: &str) -> Vec<Value> {
    let mut images = Vec::new();
    if let Some(outputs) = history
        .get(prompt_id)
        .and_then(|entry| entry.get("outputs"))
        .and_then(Value::as_object)
    {
        for node in outputs.values() {
            if let Some(list) = node.get("images").and_then(Value::as_array) {
                images.extend(list.iter().cloned());
            }
        }
    }
    images
}

#[derive(Debug, Clone)]
pub struct ComfyUiOptions {
    pub base_url: Option<String>,
    pub checkpoint: Option<String>,
    /// Full workflow override (node graph JSON); `{{prompt}}` string
    /// values are substituted with the request prompt.
    pub workflow: Option<Value>,
    pub poll_interval: Duration,
    pub timeout: Duration,
}

impl Default for ComfyUiOptions {
    fn default() -> Self {
        Self {
            base_url: None,
            checkpoint: None,
            workflow: None,
            poll_interval: Duration::from_millis(1_000),
            timeout: Duration::from_secs(300),
        }
    }
}

fn substitute_prompt(value: &mut Value, prompt: &str) {
    match value {
        Value::String(s) => {
            if s.contains("{{prompt}}") {
                *s = s.replace("{{prompt}}", prompt);
            }
        }
        Value::Array(items) => items.iter_mut().for_each(|v| substitute_prompt(v, prompt)),
        Value::Object(map) => map.values_mut().for_each(|v| substitute_prompt(v, prompt)),
        _ => {}
    }
}

/// Generate `n` images: POST `/prompt`, poll `/history/{id}`, GET
/// `/view` per output. Returns `(base64, mime)` pairs.
pub async fn comfyui_generate(
    prompt: &str,
    model: Option<&str>,
    size: Option<&str>,
    n: u32,
    options: &ComfyUiOptions,
) -> TransportResult<Vec<(String, String)>> {
    let base = options
        .base_url
        .as_deref()
        .unwrap_or(COMFYUI_DEFAULT_BASE)
        .trim_end_matches('/')
        .to_string();
    let (width, height) = parse_size(size, 1024, 1024);
    let http = client()?;
    let mut out = Vec::new();
    for i in 0..n.max(1) {
        let workflow = match &options.workflow {
            Some(wf) => {
                let mut wf = wf.clone();
                substitute_prompt(&mut wf, prompt);
                wf
            }
            None => {
                let seed = u64::from_le_bytes(
                    crate::entropy::random_bytes(8).try_into().unwrap_or([0; 8]),
                ) % (1 << 31);
                comfyui_default_workflow(
                    prompt,
                    model,
                    options.checkpoint.as_deref(),
                    width,
                    height,
                    seed + i as u64,
                )
            }
        };
        let client_id = crate::entropy::random_uuid();
        let res = http
            .post(format!("{base}/prompt"))
            .json(&json!({"prompt": workflow, "client_id": client_id}))
            .send()
            .await
            .map_err(|e| TransportError::upstream(format!("ComfyUI /prompt failed: {e}")))?;
        let status = res.status().as_u16();
        let body: Value = read_json_capped(res, MAX_UPSTREAM_BODY_BYTES)
            .await
            .map_err(|e| TransportError::upstream(format!("ComfyUI /prompt parse: {e}")))?;
        if status != 200 {
            return Err(TransportError::new(
                status,
                format!("ComfyUI /prompt rejected: {body}"),
            ));
        }
        if let Some(errors) = body
            .get("node_errors")
            .filter(|e| e.as_object().is_some_and(|o| !o.is_empty()))
        {
            return Err(TransportError::new(
                400,
                format!("ComfyUI node_errors: {errors}"),
            ));
        }
        let prompt_id = body
            .get("prompt_id")
            .and_then(Value::as_str)
            .ok_or_else(|| TransportError::upstream("ComfyUI /prompt returned no prompt_id"))?
            .to_string();

        let deadline = std::time::Instant::now() + options.timeout;
        let images = loop {
            let res = http
                .get(format!("{base}/history/{prompt_id}"))
                .send()
                .await
                .map_err(|e| TransportError::upstream(format!("ComfyUI /history failed: {e}")))?;
            let history: Value = read_json_capped(res, MAX_UPSTREAM_BODY_BYTES)
                .await
                .map_err(|e| TransportError::upstream(format!("ComfyUI /history parse: {e}")))?;
            if let Some(status_obj) = history
                .get(&prompt_id)
                .and_then(|e| e.get("status"))
                .filter(|s| s.get("status_str").and_then(Value::as_str) == Some("error"))
            {
                return Err(TransportError::upstream(format!(
                    "ComfyUI execution error: {status_obj}"
                )));
            }
            let images = comfyui_history_images(&history, &prompt_id);
            if !images.is_empty() {
                break images;
            }
            if std::time::Instant::now() >= deadline {
                return Err(TransportError::new(
                    504,
                    "ComfyUI generation did not finish in time",
                ));
            }
            tokio::time::sleep(options.poll_interval).await;
        };

        for image in images {
            let filename = image
                .get("filename")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let subfolder = image
                .get("subfolder")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let kind = image
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or("output");
            let query = form_encode(&[
                ("filename", filename),
                ("subfolder", subfolder),
                ("type", kind),
            ]);
            let res = http
                .get(format!("{base}/view?{query}"))
                .send()
                .await
                .map_err(|e| TransportError::upstream(format!("ComfyUI /view failed: {e}")))?;
            if !res.status().is_success() {
                return Err(TransportError::upstream(format!(
                    "ComfyUI /view failed: {}",
                    res.status().as_u16()
                )));
            }
            let mime = res
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("image/png")
                .split(';')
                .next()
                .unwrap_or("image/png")
                .to_string();
            let bytes = read_body_capped(res, MAX_UPSTREAM_MEDIA_BYTES)
                .await
                .map_err(|e| TransportError::upstream(e.to_string()))?;
            out.push((b64(&bytes), mime));
        }
    }
    Ok(out)
}

pub fn parse_size(size: Option<&str>, default_w: u32, default_h: u32) -> (u32, u32) {
    if let Some((w, h)) = size
        .and_then(|s| s.split_once(['x', 'X']))
        .and_then(|(w, h)| Some((w.trim().parse().ok()?, h.trim().parse().ok()?)))
    {
        return (w, h);
    }
    (default_w, default_h)
}

// ---------------------------------------------------------------------------
// veoaifree-web (oracle executors/veoaifree-web.js)
// ---------------------------------------------------------------------------

pub const VEO_FREE_BASE: &str = "https://veoaifree.com";
const VEO_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/149.0.0.0 Safari/537.36";

/// `nonce":"([a-f0-9]+)"` scrape.
pub fn parse_veo_nonce(html: &str) -> Option<String> {
    let needle = "nonce\":\"";
    let start = html.find(needle)? + needle.len();
    let hex: String = html[start..]
        .chars()
        .take_while(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        .collect();
    if hex.is_empty() { None } else { Some(hex) }
}

pub fn veo_aspect_ratio(size: Option<&str>, prefix: &str) -> String {
    let value = size.unwrap_or_default().to_lowercase();
    if value.contains("9:16") || value.contains("portrait") {
        format!("{prefix}_PORTRAIT")
    } else if value.contains("1:1") || value.contains("square") {
        format!("{prefix}_SQUARE")
    } else {
        format!("{prefix}_LANDSCAPE")
    }
}

/// Private/loopback literal check.
pub fn is_private_address(addr: &str) -> bool {
    let raw = addr
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_lowercase();
    let mapped = raw.strip_prefix("::ffff:").unwrap_or(&raw);
    if let Ok(ip) = mapped.parse::<std::net::Ipv4Addr>() {
        let [o1, o2, _, _] = ip.octets();
        return o1 == 0
            || o1 == 10
            || o1 == 127
            || o1 >= 224
            || (o1 == 172 && (16..=31).contains(&o2))
            || (o1 == 192 && o2 == 168)
            || (o1 == 169 && o2 == 254);
    }
    mapped == "::1"
        || mapped.starts_with("fc")
        || mapped.starts_with("fd")
        || mapped.starts_with("fe80")
        || mapped.starts_with("fe9")
        || mapped.starts_with("fea")
        || mapped.starts_with("feb")
}

struct VeoSession {
    http: reqwest::Client,
    base: String,
    cookie: String,
    /// Loopback test seam: skip https/SSRF artifact guard.
    allow_private_artifact: bool,
}

impl VeoSession {
    async fn get_text(&mut self, url: &str) -> TransportResult<String> {
        let mut req = self
            .http
            .get(url)
            .header("User-Agent", VEO_UA)
            .header("Referer", format!("{}/", self.base));
        if !self.cookie.is_empty() {
            req = req.header("Cookie", &self.cookie);
        }
        let res = req
            .send()
            .await
            .map_err(|e| TransportError::upstream(e.to_string()))?;
        self.merge_cookies(&res);
        read_text_capped(res, MAX_UPSTREAM_BODY_BYTES)
            .await
            .map_err(|e| TransportError::upstream(e.to_string()))
    }

    async fn post_ajax(&mut self, nonce: &str, params: &[(&str, &str)]) -> TransportResult<String> {
        let mut pairs: Vec<(&str, &str)> =
            vec![("action", "veo_video_generator"), ("nonce", nonce)];
        pairs.extend_from_slice(params);
        let mut req = self
            .http
            .post(format!("{}/wp-admin/admin-ajax.php", self.base))
            .header("User-Agent", VEO_UA)
            .header("Referer", format!("{}/", self.base))
            .header("Content-Type", "application/x-www-form-urlencoded")
            .header("Origin", &self.base)
            .body(form_encode(&pairs));
        if !self.cookie.is_empty() {
            req = req.header("Cookie", &self.cookie);
        }
        let res = req
            .send()
            .await
            .map_err(|e| TransportError::upstream(e.to_string()))?;
        self.merge_cookies(&res);
        read_text_capped(res, MAX_UPSTREAM_BODY_BYTES)
            .await
            .map_err(|e| TransportError::upstream(e.to_string()))
    }

    fn merge_cookies(&mut self, res: &reqwest::Response) {
        let mut jar: Vec<(String, String)> = self
            .cookie
            .split(';')
            .filter_map(|part| {
                let (name, value) = part.trim().split_once('=')?;
                Some((name.to_string(), value.to_string()))
            })
            .collect();
        for header in res.headers().get_all(reqwest::header::SET_COOKIE) {
            if let Ok(raw) = header.to_str()
                && let Some(pair) = raw.split(';').next()
                && let Some((name, value)) = pair.trim().split_once('=')
                && !value.is_empty()
            {
                jar.retain(|(n, _)| n != name);
                jar.push((name.to_string(), value.to_string()));
            }
        }
        self.cookie = jar
            .iter()
            .map(|(n, v)| format!("{n}={v}"))
            .collect::<Vec<_>>()
            .join("; ");
    }

    async fn download_artifact(&mut self, url: &str) -> TransportResult<Vec<u8>> {
        // Oracle: https only, public host only, ≤3 redirects, MP4
        // `ftyp` sniff, 100MB cap, retryable 202/404/409/425.
        let mut current = url.to_string();
        for _ in 0..=3 {
            let parsed = url::Url::parse(&current)
                .map_err(|e| TransportError::upstream(format!("artifact URL: {e}")))?;
            // The artifact URL comes from the upstream poll response,
            // so every redirect hop is resolve-validate-pinned
            // (`ssrf_guard`): the previous literal-host + DNS
            // pre-check missed mapped/NAT64/CGNAT spellings and left
            // a DNS-rebinding TOCTOU between check and connect, and
            // the session cookie rode to whatever host the artifact
            // (or its redirect) named. Cookie now only goes to the
            // session base host. `allow_private_artifact` is the
            // loopback-fixture seam (base_url override).
            let referer = format!("{}/", self.base);
            let base_host = url::Url::parse(&self.base)
                .ok()
                .and_then(|u| u.host_str().map(str::to_lowercase));
            let same_host = parsed
                .host_str()
                .map(str::to_lowercase)
                .is_some_and(|h| Some(&h) == base_host.as_ref());
            let mut headers: Vec<(&str, &str)> =
                vec![("User-Agent", VEO_UA), ("Referer", referer.as_str())];
            if !self.cookie.is_empty() && (same_host || self.allow_private_artifact) {
                headers.push(("Cookie", self.cookie.as_str()));
            }
            let res = if self.allow_private_artifact {
                let http = reqwest::Client::builder()
                    .redirect(reqwest::redirect::Policy::none())
                    .timeout(Duration::from_secs(120))
                    .build()
                    .map_err(|e| TransportError::upstream(e.to_string()))?;
                let mut req = http.get(&current);
                for (name, value) in &headers {
                    req = req.header(*name, *value);
                }
                req.send()
                    .await
                    .map_err(|e| TransportError::upstream(e.to_string()))?
            } else {
                if parsed.scheme() != "https" {
                    return Err(TransportError::upstream("artifact URL must use HTTPS"));
                }
                let target = openproxy_core::ssrf_guard::resolve_pinned_target(&current, true)
                    .await
                    .map_err(|e| {
                        if e.contains("non-public") || e.contains("internal host") {
                            TransportError::upstream("artifact host is a blocked address")
                        } else {
                            TransportError::upstream(e)
                        }
                    })?;
                openproxy_core::ssrf_guard::send_pinned_once(
                    &target,
                    "GET",
                    &headers,
                    None,
                    Duration::from_secs(120),
                )
                .await
                .map_err(TransportError::upstream)?
            };
            let status = res.status().as_u16();
            if (300..400).contains(&status) {
                let location = res
                    .headers()
                    .get(reqwest::header::LOCATION)
                    .and_then(|v| v.to_str().ok())
                    .ok_or_else(|| {
                        TransportError::upstream("artifact redirect is missing a destination")
                    })?
                    .to_string();
                current = parsed
                    .join(&location)
                    .map(|u| u.to_string())
                    .unwrap_or(location);
                continue;
            }
            if matches!(status, 202 | 404 | 409 | 425) {
                return Err(TransportError::new(202, "artifact not available yet"));
            }
            if status != 200 {
                return Err(TransportError::upstream(format!(
                    "artifact download failed (HTTP {status})"
                )));
            }
            let ctype = res
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default()
                .split(';')
                .next()
                .unwrap_or_default()
                .trim()
                .to_lowercase();
            if !matches!(ctype.as_str(), "video/mp4" | "application/octet-stream") {
                return Err(TransportError::upstream(format!(
                    "artifact returned unsupported content type ({ctype})"
                )));
            }
            let buf = read_body_capped(res, MAX_UPSTREAM_MEDIA_BYTES)
                .await
                .map_err(|e| TransportError::upstream(e.to_string()))?;
            if buf.len() > 100 * 1024 * 1024 {
                return Err(TransportError::upstream("artifact exceeds 100MB limit"));
            }
            if buf.len() < 12 || &buf[4..8] != b"ftyp" {
                return Err(TransportError::upstream("artifact is not a valid MP4 file"));
            }
            return Ok(buf.to_vec());
        }
        Err(TransportError::upstream(
            "artifact exceeded the redirect limit",
        ))
    }
}

#[derive(Debug, Clone)]
pub struct VeoOptions {
    pub base_url: Option<String>,
    pub poll_interval: Duration,
    pub max_polls: u32,
}

impl Default for VeoOptions {
    fn default() -> Self {
        Self {
            base_url: None,
            poll_interval: Duration::from_secs(20),
            max_polls: 30,
        }
    }
}

/// One generated artifact: `{url}` or `{b64, mime}` (oracle shape).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediaArtifact {
    Url(String),
    Base64 { b64: String, mime: String },
}

/// veoaifree image (`banan-image-generator`) or video
/// (`full-video-generate` → `final-video-results` poll → MP4).
pub async fn veo_free_generate(
    prompt: &str,
    kind: &str,
    size: Option<&str>,
    options: &VeoOptions,
) -> TransportResult<Vec<MediaArtifact>> {
    if kind != "video" && kind != "image" {
        return Err(TransportError::new(
            400,
            "veoaifree-web supports image and video generation only",
        ));
    }
    if prompt.trim().is_empty() {
        return Err(TransportError::new(400, "prompt is required"));
    }
    let base = options
        .base_url
        .as_deref()
        .unwrap_or(VEO_FREE_BASE)
        .trim_end_matches('/')
        .to_string();
    let mut session = VeoSession {
        http: client()?,
        allow_private_artifact: options.base_url.is_some(),
        base: base.clone(),
        cookie: String::new(),
    };
    let html = session.get_text(&base).await?;
    let nonce = parse_veo_nonce(&html).ok_or_else(|| {
        TransportError::upstream(
            "failed to extract CSRF nonce from veoaifree.com (site layout changed or rate limited)",
        )
    })?;

    if kind == "image" {
        let aspect = veo_aspect_ratio(size, "IMAGE_ASPECT_RATIO");
        let result = session
            .post_ajax(
                &nonce,
                &[
                    ("promptIMG", prompt),
                    ("totalVariationsIMG", "1"),
                    ("aspectRatioIMG", &aspect),
                    ("actionType", "banan-image-generator"),
                ],
            )
            .await?;
        let trimmed = result.trim();
        if trimmed.is_empty() || trimmed == "0" || trimmed.to_lowercase().contains("error") {
            return Err(TransportError::upstream(format!(
                "veoaifree image generation failed: {}",
                &trimmed[..trimmed.len().min(120)]
            )));
        }
        return Ok(trimmed
            .split(',')
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(|part| {
                if part.starts_with("http://") || part.starts_with("https://") {
                    MediaArtifact::Url(part.to_string())
                } else {
                    MediaArtifact::Base64 {
                        b64: part.to_string(),
                        mime: "image/png".to_string(),
                    }
                }
            })
            .collect());
    }

    let aspect = veo_aspect_ratio(size, "VIDEO_ASPECT_RATIO");
    let gen_result = session
        .post_ajax(
            &nonce,
            &[
                ("prompt", prompt),
                ("totalVariations", "1"),
                ("aspectRatio", &aspect),
                ("actionType", "full-video-generate"),
            ],
        )
        .await?;
    let scene_data = gen_result.trim().to_string();
    if scene_data.is_empty() || scene_data == "0" || scene_data.to_lowercase().contains("error") {
        return Err(TransportError::upstream(format!(
            "veoaifree video submit failed: {}",
            &scene_data[..scene_data.len().min(120)]
        )));
    }
    for _ in 0..options.max_polls {
        tokio::time::sleep(options.poll_interval).await;
        let poll = session
            .post_ajax(
                &nonce,
                &[
                    ("sceneData", &scene_data),
                    ("actionType", "final-video-results"),
                ],
            )
            .await?;
        let poll = poll.trim();
        if poll.is_empty() || poll == "0" || poll.to_lowercase().contains("error") {
            continue;
        }
        let Some(url) = poll
            .split([',', '\n'])
            .map(str::trim)
            .find(|p| p.starts_with("http://") || p.starts_with("https://"))
        else {
            continue;
        };
        let url = url.to_string();
        // Artifact-ready retry (oracle 12 × 5s on retryable status).
        let mut last_err = None;
        for attempt in 0..12 {
            match session.download_artifact(&url).await {
                Ok(buf) => {
                    return Ok(vec![MediaArtifact::Base64 {
                        b64: b64(&buf),
                        mime: "video/mp4".to_string(),
                    }]);
                }
                Err(e) if e.status == 202 && attempt < 11 => {
                    last_err = Some(e);
                    tokio::time::sleep(Duration::from_millis(5_000)).await;
                }
                Err(e) => return Err(e),
            }
        }
        return Err(last_err
            .unwrap_or_else(|| TransportError::upstream("artifact did not become available")));
    }
    Err(TransportError::new(
        504,
        "veoaifree video generation timed out after 10 minutes",
    ))
}

#[cfg(test)]
pub(crate) mod mock {
    use std::io::{Read, Write};
    use std::sync::{Arc, Mutex};

    /// Loopback HTTP mock: routes matched by path substring, first
    /// match wins; each route is consumed `times` times then falls
    /// through to the next match (for poll sequences).
    pub struct Mock {
        pub base: String,
        pub requests: Arc<Mutex<Vec<String>>>,
    }

    pub struct Route {
        pub path: &'static str,
        pub status: u16,
        pub content_type: &'static str,
        pub extra_headers: Vec<(&'static str, String)>,
        pub body: Vec<u8>,
        pub times: usize,
    }

    impl Route {
        pub fn new(path: &'static str, body: impl Into<Vec<u8>>) -> Self {
            Self {
                path,
                status: 200,
                content_type: "application/json",
                extra_headers: Vec::new(),
                body: body.into(),
                times: usize::MAX,
            }
        }
        pub fn status(mut self, status: u16) -> Self {
            self.status = status;
            self
        }
        pub fn content_type(mut self, ct: &'static str) -> Self {
            self.content_type = ct;
            self
        }
        pub fn header(mut self, name: &'static str, value: String) -> Self {
            self.extra_headers.push((name, value));
            self
        }
        pub fn times(mut self, times: usize) -> Self {
            self.times = times;
            self
        }
    }

    impl Mock {
        pub fn start(routes: Vec<Route>) -> Mock {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            let routes = Arc::new(Mutex::new(routes));
            let requests = Arc::new(Mutex::new(Vec::new()));
            let (r2, q2) = (routes.clone(), requests.clone());
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    let Ok(mut stream) = stream else { continue };
                    let (r3, q3) = (r2.clone(), q2.clone());
                    std::thread::spawn(move || {
                        let mut buf = Vec::new();
                        let mut chunk = [0u8; 8192];
                        let head_end = loop {
                            match stream.read(&mut chunk) {
                                Ok(0) | Err(_) => return,
                                Ok(n) => {
                                    buf.extend_from_slice(&chunk[..n]);
                                    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n")
                                    {
                                        break pos + 4;
                                    }
                                }
                            }
                        };
                        let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
                        let content_length: usize = head
                            .lines()
                            .find_map(|l| {
                                l.to_lowercase()
                                    .strip_prefix("content-length:")
                                    .and_then(|v| v.trim().parse().ok())
                            })
                            .unwrap_or(0);
                        while buf.len() < head_end + content_length {
                            match stream.read(&mut chunk) {
                                Ok(0) | Err(_) => break,
                                Ok(n) => buf.extend_from_slice(&chunk[..n]),
                            }
                        }
                        q3.lock()
                            .unwrap()
                            .push(String::from_utf8_lossy(&buf).to_string());
                        let path = head
                            .lines()
                            .next()
                            .and_then(|l| l.split_whitespace().nth(1))
                            .unwrap_or("")
                            .to_string();
                        let (status, ct, extra, body) = {
                            let mut routes = r3.lock().unwrap();
                            let mut picked = None;
                            for route in routes.iter_mut() {
                                if route.times > 0 && path.contains(route.path) {
                                    route.times -= 1;
                                    picked = Some((
                                        route.status,
                                        route.content_type,
                                        route.extra_headers.clone(),
                                        route.body.clone(),
                                    ));
                                    break;
                                }
                            }
                            picked.unwrap_or((404, "application/json", Vec::new(), b"{}".to_vec()))
                        };
                        let mut resp = format!(
                            "HTTP/1.1 {status} X\r\ncontent-type: {ct}\r\ncontent-length: {}\r\nconnection: close\r\n",
                            body.len()
                        );
                        for (name, value) in extra {
                            resp.push_str(&format!("{name}: {value}\r\n"));
                        }
                        resp.push_str("\r\n");
                        let _ = stream.write_all(resp.as_bytes());
                        let _ = stream.write_all(&body);
                    });
                }
            });
            Mock {
                base: format!("http://{addr}"),
                requests,
            }
        }

        pub fn saw(&self, needle: &str) -> bool {
            self.requests
                .lock()
                .unwrap()
                .iter()
                .any(|r| r.contains(needle))
        }
        pub fn count(&self, needle: &str) -> usize {
            self.requests
                .lock()
                .unwrap()
                .iter()
                .filter(|r| r.contains(needle))
                .count()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::mock::{Mock, Route};
    use super::*;

    #[test]
    fn decompressed_frame_cap_bounds_zip_bomb() {
        use std::io::Write as _;
        // Highly compressible payload: tiny on the wire, large
        // decompressed — the amplification the cap exists for.
        let payload = vec![0u8; 1_000_000];
        let mut gz = Vec::new();
        let mut encoder = flate2::write::GzEncoder::new(&mut gz, flate2::Compression::default());
        encoder.write_all(&payload).unwrap();
        drop(encoder);
        assert!(gz.len() < payload.len() / 100, "fixture must compress");
        // Under the cap: exact round-trip.
        let out =
            read_decompressed_capped(flate2::read::GzDecoder::new(&gz[..]), 1_000_000).unwrap();
        assert_eq!(out, payload);
        // Over the cap: InvalidData naming the bound, no output.
        let err =
            read_decompressed_capped(flate2::read::GzDecoder::new(&gz[..]), 999_999).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
        assert!(err.to_string().contains("999999"), "{err}");
        // Production cap is the documented 32 MiB.
        assert_eq!(MAX_DECOMPRESSED_FRAME_BYTES, 32 * 1024 * 1024);
    }

    #[test]
    fn google_token_and_clean_and_chunks() {
        let html = r#"{"FdrFJe":"sid123","cfb2h":"bl456"}"#;
        let token = parse_google_tts_token(html).unwrap();
        assert_eq!(token.f_sid, "sid123");
        assert_eq!(token.bl, "bl456");
        assert_eq!(google_tts_clean_text("a@b, c-d"), "a b. c d");
        let long = "word ".repeat(100);
        let chunks = google_tts_chunks(&long, 200);
        assert!(chunks.len() > 1);
        assert!(chunks.iter().all(|c| c.chars().count() <= 200));
        assert_eq!(google_tts_chunks("hi", 200), vec!["hi"]);
    }

    #[test]
    fn google_response_parse() {
        let audio = "A".repeat(120);
        let inner = json!([audio]).to_string();
        let line = json!([[null, null, inner]]).to_string();
        let data = format!(")]}}\n\n123\n{line}\n");
        assert_eq!(parse_google_tts_response(&data).unwrap().len(), 120);
        assert!(parse_google_tts_response("x\ny\nz\n[]").is_err());
    }

    #[tokio::test]
    async fn google_tts_loopback() {
        let audio_b64 = b64(&[0xFFu8; 200]);
        let inner = json!([audio_b64]).to_string();
        let line = json!([[null, null, inner]]).to_string();
        let mock = Mock::start(vec![
            Route::new(
                "/_/TranslateWebserverUi/data/batchexecute",
                format!(")]}}\n\n1\n{line}\n").into_bytes(),
            )
            .content_type("text/plain"),
            Route::new("/", br#"{"FdrFJe":"sid","cfb2h":"bl"}"#.to_vec()).content_type("text/html"),
        ]);
        let (out, fmt) = google_tts_synthesize("hello", Some("en"), Some(&mock.base))
            .await
            .unwrap();
        assert_eq!(fmt, "mp3");
        assert_eq!(out, audio_b64);
        assert!(mock.saw("rpcids=jQ1olc"));
        assert!(mock.saw("f.req="));
    }

    #[test]
    fn edge_token_and_ssml() {
        let html = "params_AbusePreventionHelper = [12345,\"tok-abc\",3600];";
        let token = parse_edge_tts_token(html, "c=1".into()).unwrap();
        assert_eq!(token.key, "12345");
        assert_eq!(token.token, "tok-abc");
        let ssml = edge_tts_ssml("a & b", "en-US-AriaNeural");
        assert!(ssml.contains("xml:lang='en-US'"));
        assert!(ssml.contains("xml:gender='Female'"));
        assert!(ssml.contains("a &amp; b"));
        assert!(edge_tts_ssml("x", "en-US-MaleNeural").contains("Male"));
    }

    #[tokio::test]
    async fn edge_tts_loopback_with_retry() {
        let audio = vec![7u8; 2048];
        let mock = Mock::start(vec![
            Route::new("/tfettts", b"forbidden".to_vec())
                .status(403)
                .times(1),
            Route::new("/tfettts", audio.clone()).content_type("audio/mpeg"),
            Route::new(
                "/translator",
                b"params_AbusePreventionHelper = [9,\"tok\",1];".to_vec(),
            )
            .content_type("text/html")
            .header("set-cookie", "MUID=abc; Path=/".to_string()),
        ]);
        let (out, _) = edge_tts_synthesize("hi", None, Some(&mock.base))
            .await
            .unwrap();
        assert_eq!(out, b64(&audio));
        assert_eq!(mock.count("/tfettts"), 2);
        assert!(mock.saw("ssml="));
        assert!(mock.saw("vi-VN-HoaiMyNeural"));
    }

    #[test]
    fn local_voice_parsers() {
        let mac = "Alex en_US # Most people recognize me by my voice.\nSamantha en_US # Hello\nBad line\n";
        let voices = parse_mac_voices(mac);
        assert_eq!(voices.len(), 2);
        assert_eq!(voices[0].name, "Alex");
        assert_eq!(voices[0].locale, "en_US");
        let win = parse_win_voices(
            r#"[{"Name":"Microsoft David","Culture":"en-US","Gender":1},{"Name":"Zira","Culture":"en-GB","Gender":"Female"}]"#,
        );
        assert_eq!(win.len(), 2);
        assert_eq!(win[0].gender, "Male");
        assert_eq!(win[0].locale, "en_US");
        assert_eq!(win[1].country, "GB");
    }

    #[test]
    fn comfy_workflow_and_history() {
        let wf = comfyui_default_workflow("a cat", Some("sdxl"), None, 512, 768, 42);
        assert_eq!(wf["4"]["inputs"]["ckpt_name"], "sd_xl_base_1.0.safetensors");
        assert_eq!(wf["6"]["inputs"]["text"], "a cat");
        assert_eq!(wf["5"]["inputs"]["height"], 768);
        let history = json!({"pid": {"outputs": {"9": {"images": [
{"filename": "a.png", "subfolder": "", "type": "output"}]}}}});
        assert_eq!(comfyui_history_images(&history, "pid").len(), 1);
        assert!(comfyui_history_images(&history, "other").is_empty());
    }

    #[tokio::test]
    async fn comfyui_loopback_poll() {
        let mock = Mock::start(vec![
Route::new("/prompt", br#"{"prompt_id":"pid1","node_errors":{}}"#.to_vec()),
Route::new("/history/pid1", br#"{}"#.to_vec()).times(1),
Route::new(
"/history/pid1",
br#"{"pid1":{"outputs":{"9":{"images":[{"filename":"a.png","subfolder":"","type":"output"}]}}}}"#
.to_vec(),
),
Route::new("/view", vec![0x89u8, b'P', b'N', b'G']).content_type("image/png"),
]);
        let options = ComfyUiOptions {
            base_url: Some(mock.base.clone()),
            poll_interval: Duration::from_millis(1),
            ..Default::default()
        };
        let out = comfyui_generate("a cat", Some("sdxl"), Some("512x512"), 1, &options)
            .await
            .unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].1, "image/png");
        assert!(mock.saw("CheckpointLoaderSimple"));
        assert!(mock.saw("filename=a.png"));
    }

    #[test]
    fn veo_helpers() {
        assert_eq!(
            parse_veo_nonce(r#"{"nonce":"abc123def"}"#).unwrap(),
            "abc123def"
        );
        assert_eq!(
            veo_aspect_ratio(Some("9:16"), "VIDEO_ASPECT_RATIO"),
            "VIDEO_ASPECT_RATIO_PORTRAIT"
        );
        assert!(is_private_address("127.0.0.1"));
        assert!(is_private_address("192.168.1.1"));
        assert!(!is_private_address("8.8.8.8"));
    }

    #[tokio::test]
    async fn veo_artifact_download_blocks_private_and_downgrade() {
        // Upstream-supplied artifact URL: mapped-private, metadata
        // and CGNAT literals (all missed by the old literal check)
        // plus an https->http downgrade must be refused before any
        // connection is attempted.
        let mut session = VeoSession {
            http: client().unwrap(),
            base: VEO_FREE_BASE.to_string(),
            cookie: "session=fixture".to_string(),
            allow_private_artifact: false,
        };
        for url in [
            "https://[::ffff:7f00:1]/x.mp4",
            "https://169.254.169.254/latest/meta-data/",
            "https://100.64.0.1/x.mp4",
            "https://[64:ff9b::a9fe:a9fe]/x.mp4",
        ] {
            let err = session.download_artifact(url).await.unwrap_err();
            assert!(
                err.message.contains("blocked address"),
                "{url}: {}",
                err.message
            );
        }
        let err = session
            .download_artifact("http://8.8.8.8/x.mp4")
            .await
            .unwrap_err();
        assert!(err.message.contains("HTTPS"), "{}", err.message);
    }

    #[tokio::test]
    async fn veo_image_loopback() {
        let mock = Mock::start(vec![
            Route::new(
                "/wp-admin/admin-ajax.php",
                b"https://cdn.example/a.png,QUJD".to_vec(),
            )
            .content_type("text/plain"),
            Route::new("/", br#"{"nonce":"deadbeef"}"#.to_vec()).content_type("text/html"),
        ]);
        let options = VeoOptions {
            base_url: Some(mock.base.clone()),
            poll_interval: Duration::from_millis(1),
            max_polls: 2,
        };
        let out = veo_free_generate("a cat", "image", Some("1:1"), &options)
            .await
            .unwrap();
        assert_eq!(out.len(), 2);
        assert!(matches!(&out[0], MediaArtifact::Url(u) if u.contains("a.png")));
        assert!(mock.saw("actionType=banan-image-generator"));
        assert!(mock.saw("nonce=deadbeef"));
    }
}
