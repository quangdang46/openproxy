#![forbid(unsafe_code)]

//! Command Code `x-project-slug` derivation — `slugifyPath`.
//!
//! Real-Rust port of the one ported export of 9router
//! `open-sse/shared/commandCodeHeaders.js`, migrated off the
//! wrapper at `js/9router/open-sse/shared/commandCodeHeaders.js`.
//!
//! Semantics of [`slugify_path`], mirroring `@sindresorhus/slugify`
//! defaults exactly as the recorded JS original does:
//! 1. Per-code-point transliteration replacements (`&`→` and `, `ß`→`ss`,
//!    `🦄`→` unicorn `, accented-letter expansions, …).
//! 2. Unicode NFD decomposition, then strip combining marks U+0300–U+036F
//!    (`é`→`e`).
//! 3. Decamelize via four sequential regex passes (`ABCDef`→`ABC Def`,
//!    `fooBAR`→`foo BAR`, `fooBar`→`foo Bar`, `ABcDef`→`ABc Def`).
//! 4. Lowercase, collapse every non-`[a-z0-9]` run to `-`, trim leading
//!    and trailing dashes.
//!
//! The JS original coerces its argument with `String(value ?? "")`
//! first — arrays join with `,`, plain objects become
//! `"[object Object]"`, `null`/`undefined` become `""`. The typed API
//! takes `&str`: callers pass the already-stringified value (paths are
//! strings in every real call site — `process.cwd()`). See divergences.
//!
//! `toCommandCodeSessionUuid` + `buildCommandCodeHeaders` are also
//! ported below (sha256 derivation, cwd slug seam).
//!
//! [`slugify_path`].
//!
//! Documented divergences (`INTENTIONAL_CHANGE` candidates — see
//! docs/migration/real-crate-migration.md):
//! - **`&str` input.** JS `String(v ?? "")` coercion of non-string
//!   values (number formatting, array `,`-join, `"[object Object]"`,
//!   lone-surrogate/`$`-marker strings) is unrepresentable; the typed
//!   API slugifies exactly the string it is given. `tests/recorded.rs`
//!   reproduces the plain-JSON subset of that coercion to replay the
//!   corpus.
//! - **`String()` number formatting.** Where the JS original would
//!   stringify exotic numbers (`1e21`→`"1e+21"`, `-0`, `NaN`), the typed
//!   caller supplies the string directly — no hidden coercion.
//!
//! ## Transition artifacts
//!
//! keep working during the JS→Rust transition. The scaffold is slated for
//! deletion — see the feature comment in `Cargo.toml`.

// The real API above is `unsafe`-free and uses no JS-semantics helpers.
// scaffold's `unsafe` buffer access, so the crate cannot carry
// `#![forbid(unsafe_code)]` until that feature is deleted.

use std::sync::LazyLock;
use unicode_normalization::UnicodeNormalization;

/// `@sindresorhus/slugify` custom replacements, verbatim from the JS
/// original's table.
fn replacement(ch: char) -> Option<&'static str> {
    Some(match ch {
        '&' => " and ",
        '🦄' => " unicorn ",
        '♥' => " love ",
        'ß' => "ss",
        'ẞ' => "Ss",
        'ä' => "ae",
        'Ä' => "Ae",
        'ö' => "oe",
        'Ö' => "Oe",
        'ü' => "ue",
        'Ü' => "Ue",
        'Æ' => "AE",
        'æ' => "ae",
        'Ø' => "O",
        'ø' => "o",
        'Œ' => "OE",
        'œ' => "oe",
        'Ð' => "D",
        'ð' => "d",
        'Đ' => "D",
        'đ' => "d",
        'Þ' => "TH",
        'þ' => "th",
        'Ł' => "L",
        'ł' => "l",
        'ı' => "i",
        _ => return None,
    })
}

static RE_DECAMEL_1: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"([A-Z]{2,})([0-9]+)").unwrap());
static RE_DECAMEL_2: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"([a-z0-9]+)([A-Z]{2,})").unwrap());
static RE_DECAMEL_3: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"([a-z0-9])([A-Z])").unwrap());
static RE_DECAMEL_4: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"([A-Z]+)([A-Z][a-rt-z0-9]+)").unwrap());
static RE_NON_ALNUM: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"[^a-z0-9]+").unwrap());
static RE_DASH_TRIM: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"^-+|-+$").unwrap());

/// Slugify a path/string with `@sindresorhus/slugify` defaults.
///
/// Port of `slugifyPath` (`open-sse/shared/commandCodeHeaders.js:40`).
/// `"/home/u/My Project"` → `"home-u-my-project"`. Empty or
/// all-punctuation input yields `""`.
pub fn slugify_path(input: &str) -> String {
    // Transliterate: per-code-point replacement, then NFD + strip
    // U+0300..=U+036F combining marks.
    let mut out = String::new();
    for ch in input.chars() {
        match replacement(ch) {
            Some(r) => out.push_str(r),
            None => out.push(ch),
        }
    }
    let decomposed: String = out
        .nfd()
        .filter(|c| !('\u{0300}'..='\u{036f}').contains(c))
        .collect();

    // Decamelize: four sequential global replaces.
    let d = RE_DECAMEL_1.replace_all(&decomposed, "$1 $2");
    let d = RE_DECAMEL_2.replace_all(&d, "$1 $2");
    let d = RE_DECAMEL_3.replace_all(&d, "$1 $2");
    let d = RE_DECAMEL_4.replace_all(&d, "$1 $2");

    let lower = d.to_lowercase();
    let slug = RE_NON_ALNUM.replace_all(&lower, "-");
    let slug = RE_DASH_TRIM.replace_all(&slug, "");
    slug.into_owned()
}

/// `toCommandCodeSessionUuid(sessionId)` (`commandCodeHeaders.js:26`):
/// deterministic UUID-shaped sha256 derivation; empty -> random UUID.
pub fn to_command_code_session_uuid(session_id: Option<&str>) -> String {
    use sha2::{Digest, Sha256};
    let Some(session_id) = session_id.filter(|s| !s.is_empty()) else {
        return random_uuid();
    };
    let mut h = Sha256::new();
    h.update(session_id.as_bytes());
    let hex: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
    let variant = {
        let n = u8::from_str_radix(&hex[16..17], 16).unwrap_or(0);
        format!("{:x}", (n & 0x3) | 0x8)
    };
    format!(
        "{}-{}-4{}-{}{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[13..16],
        variant,
        &hex[17..20],
        &hex[20..32]
    )
}

fn random_uuid() -> String {
    use rand::RngCore;
    let mut b = [0u8; 16];
    rand::rng().fill_bytes(&mut b);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0],
        b[1],
        b[2],
        b[3],
        b[4],
        b[5],
        b[6],
        b[7],
        b[8],
        b[9],
        b[10],
        b[11],
        b[12],
        b[13],
        b[14],
        b[15]
    )
}

/// Static registry headers (`registry/commandcode.js` transport).
pub const COMMAND_CODE_STATIC_HEADERS: &[(&str, &str)] = &[
    ("User-Agent", "cli"),
    ("x-command-code-version", "1.88.5"),
    ("x-cli-environment", "production"),
    ("x-cli-surface", "cli"),
    ("x-taste-learning", "false"),
];

/// `buildCommandCodeHeaders({apiKey, sessionId, accept})`
/// (`commandCodeHeaders.js:40-50`) with explicit working dir seam.
pub fn build_command_code_headers_in(
    api_key: Option<&str>,
    session_id: Option<&str>,
    accept: Option<&str>,
    working_dir: &str,
) -> Vec<(String, String)> {
    let mut headers: Vec<(String, String)> =
        vec![("Content-Type".into(), "application/json".into())];
    for (k, v) in COMMAND_CODE_STATIC_HEADERS {
        headers.push((k.to_string(), v.to_string()));
    }
    headers.push(("x-project-slug".into(), slugify_path(working_dir)));
    headers.push((
        "x-session-id".into(),
        session_id
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(random_uuid),
    ));
    if let Some(key) = api_key.filter(|s| !s.is_empty()) {
        headers.push(("Authorization".into(), format!("Bearer {key}")));
    }
    if let Some(accept) = accept.filter(|s| !s.is_empty()) {
        headers.push(("Accept".into(), accept.to_string()));
    }
    headers
}

/// [`build_command_code_headers_in`] over the process cwd.
pub fn build_command_code_headers(
    api_key: Option<&str>,
    session_id: Option<&str>,
    accept: Option<&str>,
) -> Vec<(String, String)> {
    let cwd = std::env::current_dir()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    build_command_code_headers_in(api_key, session_id, accept, &cwd)
}
