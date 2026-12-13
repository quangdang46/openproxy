#![forbid(unsafe_code)]

/// Port of the base-URL sanitization block
/// (`src/app/api/provider-nodes/[id]/route.js:33-49`).
///
/// `base_url` is the already-trimmed-then-retrimmed candidate: the JS does
/// `baseUrl.trim()` first, then, per node type:
/// - `anthropic-compatible`: strip ONE trailing `/`, then strip a trailing
///   `/messages` (9 chars) if present.
/// - `custom-embedding`: strip ONE trailing `/`, then strip a trailing
///   `/embeddings` (11 chars) if present.
/// - any other type: returned unchanged (still trimmed).
///
/// JS `String.prototype.trim` removes Unicode whitespace; Rust `trim` does
/// the same for the whitespace set. `slice(0, -n)` removes the last `n`
/// UTF-16 code units — all suffixes here are ASCII so `strip_suffix` is
/// exact.
pub fn sanitize_provider_node_base_url(node_type: String, base_url: String) -> String {
    let mut s = base_url.trim().to_string();
    if node_type == "anthropic-compatible" {
        if s.ends_with('/') {
            s.pop();
        }
        if s.ends_with("/messages") {
            s.truncate(s.len() - "/messages".len());
        }
    }
    if node_type == "custom-embedding" {
        if s.ends_with('/') {
            s.pop();
        }
        if s.ends_with("/embeddings") {
            s.truncate(s.len() - "/embeddings".len());
        }
    }
    s
}
