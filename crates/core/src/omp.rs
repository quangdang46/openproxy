#![forbid(unsafe_code)]

//! The Rust port of `src/app/api/cli-tools/omp-settings/`.
//!
//! all three are Next.js route handlers doing `child_process.exec`
//! (`which`/`where omp`), `fs/promises` reads/writes under `~/.omp/agent`,
//! an optional `better-sqlite3`/`node:sqlite` write to `agent.db`, and
//! `NextResponse.json` — all IO/process-bound.
//!
//! Two pure helpers ARE portable and are bound below as extra native
//! exports (not part of the original module's public API, so `record`
//! cannot reach them; verified by reading only):
//! - `has9RouterInYml` (`route.js:47`)
//! - `buildOmpProviderYaml` (`route.js:53`)
//!
//! `record` records 0 cases because `exports` is empty; the original is a
//! `"use server"` module importing `next/server`, `fs/promises`,
//! `child_process` and `../resolveApiKey.js` anyway.

/// Port of `has9RouterInYml` (`src/app/api/cli-tools/omp-settings/route.js:47`).
///
/// `if (!content) return false;` then `content.includes("9router:") ||
/// content.includes("localhost:20128")`. For a `String` argument the falsy
/// case is only `""`, and `"".includes(x)` is false for both needles, so
/// the contains-checks alone are exact.
pub fn has_9_router_in_yml(content: String) -> bool {
    content.contains("9router:") || content.contains("localhost:20128")
}

/// Port of `buildOmpProviderYaml`
/// (`src/app/api/cli-tools/omp-settings/route.js:53-64`).
///
/// `normalizedBaseUrl = baseUrl.endsWith("/v1") ? baseUrl : baseUrl + "/v1"`;
/// `key = apiKey || ""` — for a `String` argument `apiKey || ""` is `apiKey`
/// except when empty, which yields `""` either way, so the parameter is used
/// verbatim. The template literal is reproduced byte-for-byte (2-space
/// provider indent, 4-space keys, `discovery:` block).
pub fn build_omp_provider_yaml(base_url: String, api_key: String) -> String {
    let normalized = if base_url.ends_with("/v1") {
        base_url
    } else {
        format!("{base_url}/v1")
    };
    format!(
        "  9router:\n    baseUrl: {normalized}\n    apiKey: {api_key}\n    api: openai-completions\n    authHeader: true\n    disableStrictTools: true\n    discovery:\n      type: proxy"
    )
}
