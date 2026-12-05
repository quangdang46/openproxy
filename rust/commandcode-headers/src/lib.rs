//! Command Code `x-project-slug` derivation — `slugifyPath`.
//!
//! Real-Rust port of the one ported export of 9router
//! `open-sse/shared/commandCodeHeaders.js`, migrated off the
//! rust-anything JS-semantics scaffold. Reference behavior: the JS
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
//! The other two JS exports stay JS-only: `toCommandCodeSessionUuid`
//! needs `node:crypto` (sha256/randomUUID) and `buildCommandCodeHeaders`
//! reads `process.cwd()` + the provider registry — none of that crosses
//! a pure-function boundary.
//!
//! Recorded-case verification: `tests/recorded.rs` replays the
//! rust-anything `cases.jsonl` corpus (12 cases) through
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
//! `src/{js,utf16,wire,port}.rs` + `src/napi.rs` are the rust-anything
//! port-format scaffold, compiled only under the non-default `napi-compat`
//! feature so `index.cjs` / `js/9router/open-sse/shared/commandCodeHeaders.js`
//! keep working during the JS→Rust transition. The scaffold is slated for
//! deletion — see the feature comment in `Cargo.toml`.

// The real API above is `unsafe`-free and uses no JS-semantics helpers.
// The `napi-compat` transition module (src/napi.rs) retains the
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

// ---- transition-only NAPI bridge (feature `napi-compat`) --------------------

#[cfg(feature = "napi-compat")]
pub mod js;
#[cfg(feature = "napi-compat")]
mod napi;
#[cfg(feature = "napi-compat")]
pub mod port;
#[cfg(feature = "napi-compat")]
pub mod utf16;
#[cfg(feature = "napi-compat")]
pub(crate) mod wire;
