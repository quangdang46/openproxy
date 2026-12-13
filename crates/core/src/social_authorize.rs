#![forbid(unsafe_code)]

//! Port of `src/app/api/oauth/kiro/social-authorize/route.js`:
//! provider guard, PKCE generation (`lib/oauth/utils/pkce.js:31-41`),
//! and the Kiro Cognito social login URL
//! (`lib/oauth/services/kiro.js:133-138` `buildSocialLoginUrl`).
//! The server route (`oauth_extra_routes::kiro_social_authorize`)
//! implements the same flow over HTTP; this is the core equivalent.

use base64::Engine as _;
use serde_json::{Value, json};
use sha2::Digest as _;

/// Provider guard (`route.js:16-21`): `"google"`/`"github"` only.
pub fn validate_provider(provider: Option<&str>) -> Result<String, Value> {
    match provider {
        Some("google") | Some("github") => Ok(provider.unwrap().to_string()),
        _ => Err(json!({"error": "Invalid provider. Use 'google' or 'github'", "status": 400})),
    }
}

fn random_b64url(bytes: usize) -> String {
    // Oracle: crypto.randomBytes(32).toString("base64url").
    let mut buf = vec![0u8; bytes];
    let filled = std::fs::File::open("/dev/urandom")
        .and_then(|mut f| {
            use std::io::Read as _;
            f.read_exact(&mut buf)
        })
        .is_ok();
    if !filled {
        use rand::RngCore as _;
        rand::rng().fill_bytes(&mut buf);
    }
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&buf)
}

/// `KiroService.buildSocialLoginUrl` (`kiro.js:133-138`).
pub fn build_social_login_url(provider: &str, code_challenge: &str, state: &str) -> String {
    let idp = if provider == "google" {
        "Google"
    } else {
        "Github"
    };
    // AWS Cognito only whitelists the kiro:// protocol.
    let redirect_uri = "kiro://kiro.kiroAgent/authenticate-success";
    let encoded = redirect_uri.replace(':', "%3A").replace('/', "%2F");
    format!(
        "https://prod.us-east-1.auth.desktop.kiro.dev/login?idp={idp}&redirect_uri={encoded}&code_challenge={code_challenge}&code_challenge_method=S256&state={state}&prompt=select_account"
    )
}

fn provider_from_request(request: &Value) -> Option<String> {
    if let Some(p) = request.get("provider").and_then(Value::as_str) {
        return Some(p.to_string());
    }
    if let Some(p) = request
        .get("searchParams")
        .and_then(|s| s.get("provider"))
        .and_then(Value::as_str)
    {
        return Some(p.to_string());
    }
    if let Some(url) = request.get("url").and_then(Value::as_str)
        && let Ok(parsed) = url::Url::parse(url)
    {
        return parsed
            .query_pairs()
            .find(|(k, _)| k == "provider")
            .map(|(_, v)| v.into_owned());
    }
    None
}

/// GET handler (`route.js:11-38`): PKCE + social login URL.
/// Invalid provider returns the oracle 400 shape as a value
/// (`{error, status: 400}`), mirroring `validate_provider`.
pub async fn get(request: Value) -> Result<Value, String> {
    let provider = match validate_provider(provider_from_request(&request).as_deref()) {
        Ok(p) => p,
        Err(shape) => return Ok(shape),
    };
    // generatePKCE() — 32-byte verifier/state, S256 challenge.
    let code_verifier = random_b64url(32);
    let code_challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(sha2::Sha256::digest(code_verifier.as_bytes()));
    let state = random_b64url(32);
    let auth_url = build_social_login_url(&provider, &code_challenge, &state);
    Ok(json!({
        "authUrl": auth_url,
        "state": state,
        "codeVerifier": code_verifier,
        "codeChallenge": code_challenge,
        "provider": provider,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn get_builds_pkce_social_url() {
        let out = get(json!({"provider": "google"})).await.unwrap();
        assert_eq!(out["provider"], "google");
        let url = out["authUrl"].as_str().unwrap();
        assert!(url.starts_with(
            "https://prod.us-east-1.auth.desktop.kiro.dev/login?idp=Google&redirect_uri=kiro%3A%2F%2Fkiro.kiroAgent%2Fauthenticate-success&code_challenge="
        ));
        assert!(url.contains("&code_challenge_method=S256&state="));
        let verifier = out["codeVerifier"].as_str().unwrap();
        let expect = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(sha2::Sha256::digest(verifier.as_bytes()));
        assert_eq!(out["codeChallenge"], expect);
        assert_eq!(verifier.len(), 43);
    }

    #[tokio::test]
    async fn get_rejects_bad_provider() {
        let out = get(json!({"provider": "gitlab"})).await.unwrap();
        assert_eq!(out["status"], 400);
        let out =
            get(json!({"url": "http://localhost/api/oauth/kiro/social-authorize?provider=github"}))
                .await
                .unwrap();
        assert_eq!(out["provider"], "github");
    }
}
