//! OIDC/SAML test + password-change routes.
//!
//! Oracles:
//! - `js/9router/src/app/api/auth/oidc/test/route.js`
//! - `js/9router/src/app/api/auth/oidc/start/route.js` (web calls the
//!   same flow at `/api/auth/oidc/login`)
//! - `js/9router/src/app/api/auth/oidc/callback/route.js`
//! - `js/9router/src/app/api/auth/saml/test/route.js`
//! - `js/9router/src/app/api/auth/saml/start/route.js`
//! - `js/9router/src/app/api/auth/saml/acs/route.js`
//! - `js/9router/src/app/api/auth/saml/metadata/route.js`
//!
//! Wiring:
//! - OIDC callback: real code exchange + remote-JWKS ID-token
//!   verification (`openproxy_auth::oidc_jwt`, oracle `oidc.js:196-209`
//!   `jwtVerify` with issuer/audience/nonce; RS256/384/512,
//!   PS256/384/512, ES256/384, EdDSA (Ed25519), and HS256/384/512 via the client secret,
//!   with alg-confusion/`none` rejection and discovery
//!   `id_token_signing_alg_values_supported` enforcement),
//!   then the same dashboard session cookie password login mints
//!   (`set_dashboard_auth_cookie`, oracle `callback/route.js:74-82`).
//!   Verification failure redirects to `/login?error=<message>` like
//!   the oracle catch block — a session is never minted unverified.
//! - SAML ACS: XML-DSig validation in `openproxy_auth::saml_dsig`
//!   (enveloped signature, digest, exclusive c14n, IdP cert from
//!   settings, Conditions/Audience/Recipient, 60 s skew — oracle
//!   `saml.js:88-102,131-161`), including `EncryptedAssertion`
//!   decryption with the SP key (AES-CBC/GCM + RSA-OAEP/1.5 key
//!   transport; the oracle configures no decryption key, so this is
//!   parity-plus enabled by the SP identity), then session
//!   minting (`acs/route.js:49-62`).
//! - SAML SP identity: the oracle has no SP keypair (IdP cert passed
//!   as `cert`, dummy cert in metadata, unsigned AuthnRequest). Here a
//!   real RSA-2048 SP keypair + self-signed cert is generated and
//!   persisted under `<data_dir>/saml-sp-{key,cert}.pem` (key 0600),
//!   or taken from settings `samlSpPrivateKey`/`samlSpCert` when both
//!   are configured. Metadata carries that cert (never the dummy) and
//!   the AuthnRequest redirect is signed (rsa-sha256) with it.
//!   Deviation from oracle is deliberate and documented; IdPs that
//!   pin SP metadata get a stable, real identity.
//! - `/api/auth/password`: NO JS oracle in `js/9router` (confirmed by
//!   searching `js/9router/src/app/api/auth/**`). The contract follows the
//!   OpenProxy reference (`reference/openproxy/src/server/api/auth.rs`
//!   `change_password`, ~:788): `newPassword` min 8 chars, verify
//!   `currentPassword` against the stored bcrypt hash when one exists,
//!   hash + persist to `settings.password`. Session invalidation via a
//!   token epoch (reference `increment_token_epoch`): rotating an
//!   already-set password increments `settings.tokenEpoch`; session
//!   JWTs carry an `epoch` claim and only validate while it equals
//!   the current epoch (see [`current_token_epoch`] /
//!   [`session_epoch_valid`]). OIDC/SAML minting here embeds the
//!   epoch; password-login minting (`auth_routes.rs`), auth-status
//!   (`session_from`), guard enforcement (`guard.rs`), and the
//!   settings-PATCH rotation path (`lib.rs`) use the same helpers,
//!   so `sessionsInvalidated: true` holds end-to-end.
//!
//! Notes:
//! - Auth/guard enforcement for `/api/*` is handled by the dashboard guard
//!   middleware (`guard.rs`), which is the Rust equivalent of the oracle's
//!   `canAccessTestRoute()` gate for authenticated dashboard routes.
//! - OIDC: validates required fields like the oracle, performs a real
//!   discovery fetch (`GET {issuer}/.well-known/openid-configuration`) via
//!   reqwest, and returns the oracle-shaped response. Client-secret
//!   probing posts the fake-code grant to the token endpoint
//!   (`probe_oidc_client_secret`).
//! - SAML test: validates required fields/URL/cert format minimally
//!   (trim, URL parse, X.509 formatting), same as the oracle test route.

use axum::{
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Json, Response},
};
use serde_json::{json, Value};

use crate::AppState;

fn err(status: StatusCode, msg: &str) -> Response {
    (status, Json(json!({ "error": msg }))).into_response()
}

fn body_str(body: &Value, key: &str) -> Option<String> {
    body.get(key).and_then(Value::as_str).map(str::to_string)
}

fn has_own(body: &Value, key: &str) -> bool {
    body.as_object().is_some_and(|o| o.contains_key(key))
}

fn trim_or_empty(v: Option<String>) -> String {
    v.unwrap_or_default().trim().to_string()
}

fn setting_str(settings: &Value, key: &str) -> String {
    settings
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string()
}

fn trim_trailing_slashes(value: &str) -> String {
    value.trim().trim_end_matches('/').to_string()
}

fn public_origin(headers: &HeaderMap) -> String {
    let configured = std::env::var("BASE_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            std::env::var("NEXT_PUBLIC_BASE_URL")
                .ok()
                .filter(|s| !s.trim().is_empty())
        });
    if let Some(base) = configured {
        return trim_trailing_slashes(&base);
    }

    let forwarded_proto = headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let forwarded_host = headers
        .get("x-forwarded-host")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let host = if !forwarded_host.is_empty() {
        forwarded_host
    } else {
        headers
            .get("host")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
    };
    if !host.is_empty() {
        let protocol = if !forwarded_proto.is_empty() {
            forwarded_proto.trim_end_matches(':')
        } else {
            "http"
        };
        return format!("{}://{}", protocol, host)
            .trim_end_matches('/')
            .to_string();
    }

    "http://localhost".to_string()
}

fn normalize_oidc_scopes(value: &str) -> String {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        "openid profile email".to_string()
    } else {
        trimmed.to_string()
    }
}

fn looks_like_valid_url(value: &str) -> bool {
    reqwest::Url::parse(value).is_ok()
}

fn cert_has_begin_marker(cert: &str) -> bool {
    cert.contains("-----BEGIN CERTIFICATE-----")
}

/// Whether a test issuer is the stored issuer (trailing-slash and
/// scheme/host-case insensitive; path stays case-sensitive).
fn issuer_matches_stored(issuer_url: &str, stored_issuer: &str) -> bool {
    if stored_issuer.is_empty() {
        return false;
    }
    let normalize = |raw: &str| -> Option<String> {
        let parsed = reqwest::Url::parse(raw.trim()).ok()?;
        let host = parsed.host_str()?.to_ascii_lowercase();
        let port = parsed.port().map(|p| format!(":{p}")).unwrap_or_default();
        Some(format!(
            "{}://{host}{port}{}",
            parsed.scheme().to_ascii_lowercase(),
            parsed.path().trim_end_matches('/')
        ))
    };
    match (normalize(issuer_url), normalize(stored_issuer)) {
        (Some(a), Some(b)) => a == b,
        _ => trim_trailing_slashes(issuer_url) == trim_trailing_slashes(stored_issuer),
    }
}

fn validate_oidc_test_input(
    body: &Value,
    settings: &Value,
    headers: &HeaderMap,
) -> Result<(String, String, String, String, String), Response> {
    let issuer_url = trim_or_empty(body_str(body, "issuerUrl"));
    let issuer_url = if issuer_url.is_empty() {
        setting_str(settings, "oidcIssuerUrl")
    } else {
        issuer_url
    };

    let client_id = trim_or_empty(body_str(body, "clientId"));
    let client_id = if client_id.is_empty() {
        setting_str(settings, "oidcClientId")
    } else {
        client_id
    };

    let scopes_raw = trim_or_empty(body_str(body, "scopes"));
    let scopes = if scopes_raw.is_empty() {
        normalize_oidc_scopes(&setting_str(settings, "oidcScopes"))
    } else {
        normalize_oidc_scopes(&scopes_raw)
    };

    let client_secret = if has_own(body, "clientSecret") {
        trim_or_empty(body_str(body, "clientSecret"))
    } else if issuer_matches_stored(&issuer_url, &setting_str(settings, "oidcIssuerUrl")) {
        // Stored-secret fallback only for the stored issuer: the
        // secret is POSTed to the token_endpoint from that issuer's
        // discovery document, so falling back for a caller-supplied
        // different issuer would hand the stored secret to whatever
        // endpoint that issuer's discovery document names.
        setting_str(settings, "oidcClientSecret")
    } else {
        String::new()
    };

    if issuer_url.is_empty() {
        return Err(err(StatusCode::BAD_REQUEST, "Issuer URL is required"));
    }
    if client_id.is_empty() {
        return Err(err(StatusCode::BAD_REQUEST, "Client ID is required"));
    }

    let redirect_uri = format!("{}/api/auth/oidc/callback", public_origin(headers));
    Ok((issuer_url, client_id, scopes, client_secret, redirect_uri))
}

async fn fetch_oidc_discovery(issuer_url: &str) -> Result<Value, String> {
    let discovery_url = format!(
        "{}/.well-known/openid-configuration",
        trim_trailing_slashes(issuer_url)
    );
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .map_err(|e| e.to_string())?;
    let res = client
        .get(&discovery_url)
        .header("accept", "application/json")
        .send()
        .await
        .map_err(|e| format!("Failed to load OIDC discovery document from {discovery_url}: {e}"))?;
    if !res.status().is_success() {
        return Err(format!(
            "Failed to load OIDC discovery document from {discovery_url}"
        ));
    }
    openproxy_core::lib_auth::read_response_json_capped(
        res,
        openproxy_core::lib_auth::MAX_OIDC_JSON_BYTES,
    )
    .await
    .map_err(|e| format!("Failed to parse OIDC discovery document from {discovery_url}: {e}"))
}

fn oidc_secret_probe_skipped() -> (bool, Option<bool>, String) {
    // Empty-secret shape only. Non-empty secrets are probed for real
    // by probe_oidc_client_secret (oracle oidc.js probeOidcClientSecret).
    (
        false,
        None,
        "No client secret was provided, so secret validation was skipped.".to_string(),
    )
}

fn form_urlencode(v: &str) -> String {
    let mut out = String::new();
    for byte in v.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// Oracle: `probeOidcClientSecret` posts the fake-code grant to the token endpoint
/// and classifies invalid_client / invalid_grant (secret accepted) / success / other.
/// Network failure of the probe itself is an error → 500 at route level (oracle throws).
async fn probe_oidc_client_secret(
    token_endpoint: &str,
    client_id: &str,
    client_secret: &str,
    redirect_uri: &str,
) -> Result<(bool, Option<bool>, String), String> {
    if client_secret.is_empty() {
        return Ok(oidc_secret_probe_skipped());
    }
    let body = format!(
        "grant_type=authorization_code&client_id={}&client_secret={}&code=__oidc_test_invalid_code__&redirect_uri={}&code_verifier=__oidc_test_invalid_verifier__",
        form_urlencode(client_id),
        form_urlencode(client_secret),
        form_urlencode(redirect_uri),
    );
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .map_err(|e| e.to_string())?;
    let res = client
        .post(token_endpoint)
        .header("content-type", "application/x-www-form-urlencoded")
        .body(body)
        .send()
        .await
        .map_err(|e| format!("Failed to probe OIDC token endpoint: {e}"))?;
    let status = res.status();
    let data: Value = openproxy_core::lib_auth::read_response_json_capped(
        res,
        openproxy_core::lib_auth::MAX_OIDC_JSON_BYTES,
    )
    .await
    .unwrap_or(Value::Null);
    let error = data
        .get("error")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_lowercase();
    let error_description = data
        .get("error_description")
        .and_then(Value::as_str)
        .or_else(|| data.get("error").and_then(Value::as_str))
        .unwrap_or("")
        .to_string();
    if status.is_success() {
        return Ok((
            true,
            Some(true),
            "Client secret was accepted by the token endpoint.".to_string(),
        ));
    }
    let desc_l = error_description.to_lowercase();
    if error == "invalid_client"
        || error == "unauthorized_client"
        || desc_l.contains("client")
            && (desc_l.contains("invalid")
                || desc_l.contains("failed")
                || desc_l.contains("mismatch"))
    {
        return Ok((
            true,
            Some(false),
            if error_description.is_empty() {
                "Client secret is not valid.".to_string()
            } else {
                error_description
            },
        ));
    }
    if error == "invalid_grant"
        || error == "invalid_code"
        || desc_l.contains("grant")
        || desc_l.contains("code")
    {
        return Ok((true, Some(true), "Client secret was accepted; the token exchange failed only because the test authorization code is invalid.".to_string()));
    }
    Ok((
        true,
        None,
        if error_description.is_empty() {
            format!("Token endpoint responded with {}", status.as_u16())
        } else {
            error_description
        },
    ))
}

/// POST /api/auth/oidc/test
pub async fn oidc_test_post(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let settings = state.store.get_settings().unwrap_or(Value::Null);
    let (issuer_url, client_id, scopes, client_secret, redirect_uri) =
        match validate_oidc_test_input(&body, &settings, &headers) {
            Ok(v) => v,
            Err(resp) => return resp,
        };

    let discovery = match fetch_oidc_discovery(&issuer_url).await {
        Ok(v) => v,
        Err(message) => return err(StatusCode::INTERNAL_SERVER_ERROR, &message),
    };

    let token_endpoint = discovery
        .get("token_endpoint")
        .and_then(Value::as_str)
        .unwrap_or("");
    let (client_secret_tested, client_secret_valid, probe_message) =
        match probe_oidc_client_secret(token_endpoint, &client_id, &client_secret, &redirect_uri)
            .await
        {
            Ok(v) => v,
            Err(message) => return err(StatusCode::INTERNAL_SERVER_ERROR, &message),
        };

    if client_secret_tested && client_secret_valid == Some(false) {
        return (
            StatusCode::OK,
            Json(json!({
                "ok": false,
                "discoveryOk": true,
                "clientSecretTested": client_secret_tested,
                "clientSecretValid": client_secret_valid,
                "issuerUrl": issuer_url,
                "clientId": client_id,
                "scopes": scopes,
                "redirectUri": redirect_uri,
                "authorizationEndpoint": discovery.get("authorization_endpoint").and_then(Value::as_str).unwrap_or(""),
                "tokenEndpoint": token_endpoint,
                "jwksUri": discovery.get("jwks_uri").and_then(Value::as_str).unwrap_or(""),
                "error": format!("Discovery loaded, but the client secret is not valid: {probe_message}"),
            })),
        )
            .into_response();
    }

    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "discoveryOk": true,
            "clientSecretTested": client_secret_tested,
            "clientSecretValid": client_secret_valid,
            "issuerUrl": issuer_url,
            "clientId": client_id,
            "scopes": scopes,
            "redirectUri": redirect_uri,
            "authorizationEndpoint": discovery.get("authorization_endpoint").and_then(Value::as_str).unwrap_or(""),
            "tokenEndpoint": discovery.get("token_endpoint").and_then(Value::as_str).unwrap_or(""),
            "jwksUri": discovery.get("jwks_uri").and_then(Value::as_str).unwrap_or(""),
            "message": probe_message,
        })),
    )
        .into_response()
}

fn validate_saml_test_input(
    body: &Value,
    settings: &Value,
    headers: &HeaderMap,
) -> Result<(String, String, String, String, String), Response> {
    let saml_entry_point = trim_or_empty(body_str(body, "samlEntryPoint"));
    let saml_entry_point = if saml_entry_point.is_empty() {
        setting_str(settings, "samlEntryPoint")
    } else {
        saml_entry_point
    };

    let saml_issuer = trim_or_empty(body_str(body, "samlIssuer"));
    let saml_issuer = if saml_issuer.is_empty() {
        let from_settings = setting_str(settings, "samlIssuer");
        if from_settings.is_empty() {
            "urn:9router:sp".to_string()
        } else {
            from_settings
        }
    } else {
        saml_issuer
    };

    let saml_cert = if has_own(body, "samlCert") {
        trim_or_empty(body_str(body, "samlCert"))
    } else {
        setting_str(settings, "samlCert")
    };

    if saml_entry_point.is_empty() {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "Single Sign-On Service URL (samlEntryPoint) is required",
        ));
    }
    if !looks_like_valid_url(&saml_entry_point) {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "Single Sign-On Service URL must be a valid URL",
        ));
    }
    if saml_issuer.is_empty() {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "SP Entity ID / Issuer (samlIssuer) is required",
        ));
    }
    if saml_cert.is_empty() {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "IdP X.509 Certificate (samlCert) is required",
        ));
    }

    let formatted =
        openproxy_auth::saml::format_x509_certificate(saml_cert.clone()).unwrap_or_default();
    if formatted.is_empty() || !cert_has_begin_marker(&formatted) {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "Invalid IdP X.509 Certificate format",
        ));
    }

    let origin = public_origin(headers);
    let acs_url = format!("{origin}/api/auth/saml/acs");
    let metadata_url = format!("{origin}/api/auth/saml/metadata");
    Ok((
        saml_entry_point,
        saml_issuer,
        formatted,
        acs_url,
        metadata_url,
    ))
}

/// POST /api/auth/saml/test
pub async fn saml_test_post(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let settings = state.store.get_settings().unwrap_or(Value::Null);
    let (saml_entry_point, saml_issuer, _formatted_cert, acs_url, metadata_url) =
        match validate_saml_test_input(&body, &settings, &headers) {
            Ok(v) => v,
            Err(resp) => return resp,
        };

    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "samlEntryPoint": saml_entry_point,
            "samlIssuer": saml_issuer,
            "certValid": true,
            "acsUrl": acs_url,
            "metadataUrl": metadata_url,
            "message": "SAML 2.0 configuration verified successfully.",
        })),
    )
        .into_response()
}

/// Settings key holding the dashboard session token epoch
/// (reference `increment_token_epoch`). Absent/non-numeric = 0.
pub const TOKEN_EPOCH_SETTING: &str = "tokenEpoch";

/// Current session epoch from settings (default 0, never negative).
pub fn current_token_epoch(settings: &Value) -> i64 {
    settings
        .get(TOKEN_EPOCH_SETTING)
        .and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f.trunc() as i64)))
        .unwrap_or(0)
        .max(0)
}

/// Claims for a newly minted session: the caller's claims plus the
/// current `epoch`. Password login (`auth_routes.rs`) passes
/// `json!({})` through this.
pub fn with_session_epoch(claims: Value, settings: &Value) -> Value {
    let mut obj = match claims {
        Value::Object(obj) => obj,
        _ => serde_json::Map::new(),
    };
    obj.insert(
        "epoch".to_string(),
        Value::from(current_token_epoch(settings)),
    );
    Value::Object(obj)
}

/// Whether a verified session payload's `epoch` claim is still
/// current. A payload with no `epoch` claim (minted before epochs
/// existed) is valid only while the epoch is still 0 — the first
/// password rotation invalidates it like any other old session.
pub fn session_epoch_valid(claims: &Value, settings: &Value) -> bool {
    let current = current_token_epoch(settings);
    match claims.get("epoch") {
        Some(v) => v
            .as_i64()
            .or_else(|| v.as_f64().map(|f| f.trunc() as i64))
            .is_some_and(|epoch| epoch == current),
        None => current == 0,
    }
}

/// POST /api/auth/password
///
/// Oracle (OpenProxy reference, no JS oracle): `reference/openproxy/src/server/api/auth.rs`
/// `change_password`. Verifies current password against stored bcrypt hash
/// when present, hashes the new password (bcrypt cost 10) and persists it.
/// Rotating an already-set password also increments
/// `settings.tokenEpoch` (reference `increment_token_epoch`), so
/// every previously minted session JWT stops validating; setting
/// the first password does not (no sessions to invalidate, and
/// epoch 0 keeps pre-epoch tokens valid until a real rotation).
pub async fn password_post(State(state): State<AppState>, Json(body): Json<Value>) -> Response {
    let new_password = body
        .get("newPassword")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if new_password.len() < 8 {
        return err(
            StatusCode::BAD_REQUEST,
            "New password must be at least 8 characters long",
        );
    }

    let current = state.store.get_settings().unwrap_or(Value::Null);
    let current_hash = current
        .get("password")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    if !current_hash.is_empty() {
        let cur = body
            .get("currentPassword")
            .and_then(Value::as_str)
            .unwrap_or("");
        if cur.is_empty() {
            return err(
                StatusCode::BAD_REQUEST,
                "Current password is required to set a new password",
            );
        }
        if !openproxy_auth::password::verify_password(cur, &current_hash) {
            return err(StatusCode::UNAUTHORIZED, "Current password is incorrect");
        }
    } else if let Some(cur) = body.get("currentPassword").and_then(Value::as_str) {
        if !cur.is_empty() && cur != "123456" {
            return err(StatusCode::UNAUTHORIZED, "Current password is incorrect");
        }
    }

    let hashed = match openproxy_auth::password::hash_password(&new_password) {
        Ok(h) => h,
        Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, &e),
    };
    // Rotation of an already-set password invalidates existing
    // sessions: hash + epoch bump persist in one settings update
    // so no window exists where the new password is live but old
    // sessions still validate.
    let rotating = !current_hash.is_empty();
    let mut update = json!({ "password": hashed });
    if rotating {
        update[TOKEN_EPOCH_SETTING] = json!(current_token_epoch(&current) + 1);
    }
    if let Err(e) = state.store.update_settings(&update) {
        return err(StatusCode::INTERNAL_SERVER_ERROR, &e);
    }

    let (message, sessions_invalidated) = if rotating {
        (
            "Password changed. Existing sessions were invalidated; log in again.",
            true,
        )
    } else {
        ("Password set successfully.", false)
    };
    (
        StatusCode::OK,
        Json(json!({
            "success": true,
            "message": message,
            "sessionsInvalidated": sessions_invalidated,
        })),
    )
        .into_response()
}

// ===========================================================================
// OIDC login / callback + SAML start / ACS / metadata
// ===========================================================================

use sha2::Digest as _;

/// Cryptographically random bytes from /dev/urandom, with a
/// time/pid/counter fallback (same pattern as the cli-tools UUID helper).
fn random_bytes(n: usize) -> Vec<u8> {
    let mut out = vec![0u8; n];
    let filled = std::fs::File::open("/dev/urandom")
        .and_then(|mut f| {
            use std::io::Read;
            f.read_exact(&mut out)
        })
        .is_ok();
    if filled {
        return out;
    }
    let mut seed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
        ^ ((std::process::id() as u128) << 64);
    for b in out.iter_mut() {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        *b = (seed & 0xff) as u8;
    }
    out
}

const B64URL_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

fn b64url_encode(data: &[u8]) -> String {
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        out.push(B64URL_ALPHABET[(n >> 18 & 63) as usize] as char);
        out.push(B64URL_ALPHABET[(n >> 12 & 63) as usize] as char);
        if chunk.len() > 1 {
            out.push(B64URL_ALPHABET[(n >> 6 & 63) as usize] as char);
        }
        if chunk.len() > 2 {
            out.push(B64URL_ALPHABET[(n & 63) as usize] as char);
        }
    }
    out
}

fn cookie_value(headers: &HeaderMap, name: &str) -> Option<String> {
    let cookie = headers.get(axum::http::header::COOKIE)?.to_str().ok()?;
    for part in cookie.split(';') {
        let part = part.trim();
        if let Some((k, v)) = part.split_once('=') {
            if k.trim() == name {
                return Some(v.trim().to_string());
            }
        }
    }
    None
}

/// `should_use_secure_cookie` (oidc.js): AUTH_COOKIE_SECURE=true or
/// x-forwarded-proto https.
fn oidc_secure_cookie(headers: &HeaderMap) -> bool {
    if std::env::var("AUTH_COOKIE_SECURE")
        .map(|v| v == "true")
        .unwrap_or(false)
    {
        return true;
    }
    headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.split(',').next().unwrap_or("").trim() == "https")
}

fn oidc_cookie(name: &str, value: &str, secure: bool, max_age: u64) -> String {
    let mut c = format!("{name}={value}; HttpOnly; SameSite=Lax; Path=/; Max-Age={max_age}");
    if secure {
        c.push_str("; Secure");
    }
    c
}

fn clear_cookie(name: &str, secure: bool) -> String {
    let mut c = format!("{name}=; HttpOnly; SameSite=Lax; Path=/; Max-Age=0");
    if secure {
        c.push_str("; Secure");
    }
    c
}

/// 302 redirect with optional Set-Cookie headers.
fn redirect_with_cookies(location: &str, cookies: &[String]) -> Response {
    let mut resp = Response::builder()
        .status(StatusCode::FOUND)
        .header(axum::http::header::LOCATION, location)
        .body(axum::body::Body::empty())
        .unwrap_or_else(|_| Response::new(axum::body::Body::empty()));
    for c in cookies {
        if let Ok(v) = axum::http::HeaderValue::from_str(c) {
            resp.headers_mut().append(axum::http::header::SET_COOKIE, v);
        }
    }
    resp
}

fn oidc_redirect(origin: &str, error: &str, cookies: &[String]) -> Response {
    redirect_with_cookies(&format!("{origin}/login?error={error}"), cookies)
}

fn clear_oidc_cookies(secure: bool) -> Vec<String> {
    ["oidc_state", "oidc_nonce", "oidc_code_verifier"]
        .iter()
        .map(|n| clear_cookie(n, secure))
        .collect()
}

/// Mint the dashboard session cookie exactly as password login does
/// (`auth_routes.rs` login handler): `set_dashboard_auth_cookie` HS256
/// JWT in `auth_token`, HttpOnly, SameSite=Lax, Path=/, Max-Age=86400,
/// Secure when the request is https / AUTH_COOKIE_SECURE=true. The
/// current session `epoch` claim is embedded so a later password
/// rotation invalidates this session too.
async fn mint_dashboard_cookie(
    headers: &HeaderMap,
    claims: Value,
    settings: &Value,
) -> Result<String, String> {
    let claims = with_session_epoch(claims, settings);
    let mut store_value = Value::Null;
    let req = json!({
        "headers": {
            "x-forwarded-proto": headers.get("x-forwarded-proto").and_then(|v| v.to_str().ok()),
            "host": headers.get("host").and_then(|v| v.to_str().ok()),
        }
    });
    openproxy_core::lib_auth::set_dashboard_auth_cookie(&mut store_value, req, Some(claims))
        .await?;
    let token = store_value
        .get("value")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    if token.is_empty() {
        return Err("Failed to create session".to_string());
    }
    let secure = store_value.get("secure") == Some(&Value::Bool(true));
    let mut cookie = format!("auth_token={token}; HttpOnly; SameSite=Lax; Path=/; Max-Age=86400");
    if secure {
        cookie.push_str("; Secure");
    }
    Ok(cookie)
}

/// `encodeURIComponent` for redirect error messages (oracle catch blocks).
fn encode_uri_component(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// OIDC runtime config (oracle `getOidcRuntimeConfig`, oidc.js:50):
/// authMode in ["oidc","both"] + issuer/clientId/secret non-empty.
fn oidc_runtime_config(settings: &Value) -> Option<(String, String, String, String)> {
    let auth_mode = setting_str(settings, "authMode");
    if auth_mode != "oidc" && auth_mode != "both" {
        return None;
    }
    let issuer = setting_str(settings, "oidcIssuerUrl");
    let client_id = setting_str(settings, "oidcClientId");
    let client_secret = setting_str(settings, "oidcClientSecret");
    if issuer.is_empty() || client_id.is_empty() || client_secret.is_empty() {
        return None;
    }
    let scopes = normalize_oidc_scopes(&setting_str(settings, "oidcScopes"));
    Some((issuer, client_id, client_secret, scopes))
}

/// GET /api/auth/oidc/login — oracle `oidc/start/route.js` (the web UI
/// calls `/login`; same start semantics): discovery fetch, PKCE + state/
/// nonce cookies (600s), redirect to the IdP authorization endpoint.
pub async fn oidc_login_get(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let settings = state.store.get_settings().unwrap_or(Value::Null);
    let origin = public_origin(&headers);
    let Some((issuer, client_id, _secret, scopes)) = oidc_runtime_config(&settings) else {
        return oidc_redirect(&origin, "oidc_not_configured", &[]);
    };
    let discovery = match fetch_oidc_discovery(&issuer).await {
        Ok(d) => d,
        Err(_) => return oidc_redirect(&origin, "oidc_start_failed", &[]),
    };
    let auth_endpoint = discovery
        .get("authorization_endpoint")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if auth_endpoint.is_empty() {
        return oidc_redirect(&origin, "oidc_start_failed", &[]);
    }
    let redirect_uri = format!("{origin}/api/auth/oidc/callback");
    let state_param = b64url_encode(&random_bytes(16));
    let nonce = b64url_encode(&random_bytes(16));
    let verifier = b64url_encode(&random_bytes(32));
    let challenge = b64url_encode(&sha2::Sha256::digest(verifier.as_bytes()));
    let auth_url = match openproxy_core::lib_auth::build_oidc_authorization_url_value(json!({
        "authorizationEndpoint": auth_endpoint,
        "clientId": client_id,
        "redirectUri": redirect_uri,
        "scopes": scopes,
        "state": state_param,
        "nonce": nonce,
        "codeChallenge": challenge,
    })) {
        Ok(Value::String(u)) => u,
        _ => return oidc_redirect(&origin, "oidc_start_failed", &[]),
    };
    let secure = oidc_secure_cookie(&headers);
    let cookies = vec![
        oidc_cookie("oidc_state", &state_param, secure, 600),
        oidc_cookie("oidc_nonce", &nonce, secure, 600),
        oidc_cookie("oidc_code_verifier", &verifier, secure, 600),
    ];
    redirect_with_cookies(&auth_url, &cookies)
}

#[derive(serde::Deserialize)]
pub struct OidcCallbackQuery {
    pub code: Option<String>,
    pub state: Option<String>,
    pub error: Option<String>,
}

/// GET /api/auth/oidc/callback — oracle `oidc/callback/route.js`:
/// validate error/code/state + state/nonce/verifier cookies (:33-41),
/// exchange the code (:50-64), verify the ID token against the remote
/// JWKS with issuer/audience/nonce, mint the
/// dashboard session with OIDC claims and redirect `/dashboard`
/// (:74-82). Any failure clears the OIDC cookies and redirects
/// `/login?error=<message>` (:83-86). The issuer/JWKS URLs come from
/// the discovery document fetched from the configured issuer, so a
/// loopback mock IdP exercises the identical path in tests.
pub async fn oidc_callback_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    axum::extract::Query(q): axum::extract::Query<OidcCallbackQuery>,
) -> Response {
    let settings = state.store.get_settings().unwrap_or(Value::Null);
    let origin = public_origin(&headers);
    let secure = oidc_secure_cookie(&headers);
    let clear = clear_oidc_cookies(secure);
    if let Some(e) = q.error.filter(|e| !e.is_empty()) {
        // Oracle: `/login?error=${encodeURIComponent(error)}` (:24).
        return redirect_with_cookies(
            &format!("{origin}/login?error={}", encode_uri_component(&e)),
            &clear,
        );
    }
    let code = q.code.unwrap_or_default();
    let state_param = q.state.unwrap_or_default();
    if code.is_empty() || state_param.is_empty() {
        return oidc_redirect(&origin, "oidc_missing_code", &clear);
    }
    let cookie_state = cookie_value(&headers, "oidc_state").unwrap_or_default();
    let nonce = cookie_value(&headers, "oidc_nonce").unwrap_or_default();
    let verifier = cookie_value(&headers, "oidc_code_verifier").unwrap_or_default();
    if cookie_state.is_empty()
        || nonce.is_empty()
        || verifier.is_empty()
        || !openproxy_core::lib_auth::constant_time_eq(&cookie_state, &state_param)
    {
        return oidc_redirect(&origin, "oidc_invalid_state", &clear);
    }
    let Some((issuer, client_id, client_secret, _scopes)) = oidc_runtime_config(&settings) else {
        return oidc_redirect(&origin, "oidc_not_configured", &clear);
    };
    match oidc_callback_inner(
        &headers,
        &issuer,
        &client_id,
        &client_secret,
        &code,
        &verifier,
        &nonce,
        &origin,
        &settings,
    )
    .await
    {
        Ok(session_cookie) => {
            let mut cookies = clear.clone();
            cookies.push(session_cookie);
            redirect_with_cookies(&format!("{origin}/dashboard"), &cookies)
        }
        Err(message) => redirect_with_cookies(
            &format!("{origin}/login?error={}", encode_uri_component(&message)),
            &clear,
        ),
    }
}

#[allow(clippy::too_many_arguments)]
async fn oidc_callback_inner(
    headers: &HeaderMap,
    issuer: &str,
    client_id: &str,
    client_secret: &str,
    code: &str,
    verifier: &str,
    nonce: &str,
    origin: &str,
    settings: &Value,
) -> Result<String, String> {
    let discovery = fetch_oidc_discovery(issuer).await?;
    let discovered_issuer = discovery
        .get("issuer")
        .and_then(Value::as_str)
        .filter(|v| !v.is_empty())
        .unwrap_or(issuer)
        .to_string();
    let token_endpoint = discovery
        .get("token_endpoint")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let jwks_uri = discovery
        .get("jwks_uri")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if token_endpoint.is_empty() || jwks_uri.is_empty() {
        return Err("OIDC discovery document is missing token_endpoint or jwks_uri".into());
    }
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .map_err(|e| e.to_string())?;
    let redirect_uri = format!("{origin}/api/auth/oidc/callback");
    // Oracle exchangeOidcCode (oidc.js:109-141) via the core port.
    let token_body = openproxy_core::lib_auth::exchange_oidc_code_with(
        &client,
        json!({
            "tokenEndpoint": token_endpoint,
            "clientId": client_id,
            "clientSecret": client_secret,
            "code": code,
            "redirectUri": redirect_uri,
            "codeVerifier": verifier,
        }),
    )
    .await?;
    let id_token = token_body
        .get("id_token")
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())
        .ok_or("OIDC provider did not return an id_token")?
        .to_string();
    // Remote JWKS fetch + ID-token verification (kid/iss/aud/azp/
    // exp/nbf/nonce). Algs: RS/PS/ES via JWKS, HS via client secret;
    // discovery-advertised algs enforced when present.
    let jwks_res = client
        .get(&jwks_uri)
        .send()
        .await
        .map_err(|e| e.to_string())?
        .error_for_status()
        .map_err(|e| e.to_string())?;
    let jwks: Value = openproxy_core::lib_auth::read_response_json_capped(
        jwks_res,
        openproxy_core::lib_auth::MAX_OIDC_JSON_BYTES,
    )
    .await?;
    let allowed_algs: Vec<String> = discovery
        .get("id_token_signing_alg_values_supported")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let allowed_refs: Vec<&str> = allowed_algs.iter().map(String::as_str).collect();
    let payload = openproxy_auth::oidc_jwt::verify_oidc_id_token(
        &jwks,
        &id_token,
        &openproxy_auth::oidc_jwt::OidcVerifyOptions {
            issuer: Some(&discovered_issuer),
            audience: Some(client_id),
            nonce: Some(nonce),
            client_secret: Some(client_secret),
            allowed_algs: &allowed_refs,
            now_epoch_secs: None,
        },
    )?;
    let email = openproxy_core::lib_auth::pick_oidc_email_value(payload.clone())
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .filter(|v| !v.is_empty());
    let name = openproxy_core::lib_auth::pick_oidc_display_name_value(payload.clone())
        .ok()
        .and_then(|v| v.as_str().map(str::to_string));
    mint_dashboard_cookie(
        headers,
        json!({
            "oidc": true,
            "oidcSub": payload.get("sub").cloned().unwrap_or(Value::Null),
            "oidcEmail": email,
            "oidcName": name,
        }),
        settings,
    )
    .await
}

/// DEFLATE with stored (uncompressed) blocks — valid DEFLATE, no flate2
/// dep. Used for the SAMLRequest query parameter.
fn deflate_stored(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut offset = 0;
    loop {
        let chunk_len = (data.len() - offset).min(65_535);
        let last = offset + chunk_len >= data.len();
        out.push(if last { 1 } else { 0 });
        out.extend_from_slice(&(chunk_len as u16).to_le_bytes());
        out.extend_from_slice(&(!chunk_len as u16).to_le_bytes());
        out.extend_from_slice(&data[offset..offset + chunk_len]);
        offset += chunk_len;
        if last {
            break;
        }
    }
    out
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn saml_settings(settings: &Value) -> (String, String, String) {
    (
        setting_str(settings, "samlEntryPoint"),
        setting_str(settings, "samlIssuer"),
        setting_str(settings, "samlCert"),
    )
}

/// SAML SP identity (private key PEM + cert PEM). Resolution order:
///   1. settings `samlSpPrivateKey` + `samlSpCert` (operator-configured);
///   2. persisted `<data_dir>/saml-sp-{key,cert}.pem`;
///   3. freshly generated RSA-2048 + self-signed cert, persisted when a
///      data dir is configured (key file 0600), else kept in-process.
///
/// The private key is a secret: never logged, never returned.
fn saml_sp_identity(state: &AppState, settings: &Value) -> Result<(String, String), String> {
    let cfg_key = setting_str(settings, "samlSpPrivateKey");
    let cfg_cert = setting_str(settings, "samlSpCert");
    if !cfg_key.is_empty() && !cfg_cert.is_empty() {
        // Validate both parse and match before trusting them.
        let key = openproxy_auth::rsa_keys::parse_private_key_pem(&cfg_key)?;
        let cert_key = openproxy_auth::rsa_keys::rsa_pubkey_from_cert_or_key(&cfg_cert)?;
        use rsa::traits::PublicKeyParts as _;
        let pubkey = rsa::PublicKey::from(&key);
        if pubkey.n() != cert_key.n() || pubkey.e() != cert_key.e() {
            return Err("samlSpCert does not match samlSpPrivateKey".into());
        }
        return Ok((cfg_key, cfg_cert));
    }
    if cfg_key.is_empty() != cfg_cert.is_empty() {
        return Err("samlSpPrivateKey and samlSpCert must be configured together".into());
    }
    let persist_dir = state.data_dir.clone().or_else(|| {
        std::env::var("DATA_DIR")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .map(std::path::PathBuf::from)
    });
    if let Some(dir) = &persist_dir {
        return persisted_sp_identity(dir);
    }
    // No data dir (tests / embedded): stable in-process identity.
    static EPHEMERAL: std::sync::OnceLock<Result<(String, String), String>> =
        std::sync::OnceLock::new();
    EPHEMERAL.get_or_init(generate_sp_identity).clone()
}

/// Load-or-generate the persisted SP identity. RSA-2048 keygen is
/// slow (seconds, far slower in debug builds), so generation is
/// serialized behind a lock — concurrent first calls and the
/// startup warm-up thread share one generation instead of racing
/// to write different keypairs — and `warm_saml_sp_identity`
/// starts it at boot so the first metadata/start request does not
/// pay the keygen latency inline.
fn persisted_sp_identity(dir: &std::path::Path) -> Result<(String, String), String> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let key_path = dir.join("saml-sp-key.pem");
    let cert_path = dir.join("saml-sp-cert.pem");
    if let (Ok(key_pem), Ok(cert_pem)) = (
        std::fs::read_to_string(&key_path),
        std::fs::read_to_string(&cert_path),
    ) {
        // Reuse only a pair that parses, matches, and carries a
        // minimally encoded cert serial. A torn/crashed write can
        // leave a mismatched pair, and certs generated before the
        // DER serial fix could be rejected by strict IdP parsers;
        // either way regenerate instead of serving it forever.
        use rsa::traits::PublicKeyParts as _;
        let reusable = openproxy_auth::rsa_keys::parse_private_key_pem(&key_pem)
            .ok()
            .zip(openproxy_auth::rsa_keys::rsa_pubkey_from_cert_or_key(&cert_pem).ok())
            .is_some_and(|(key, cert_key)| {
                let pubkey = rsa::PublicKey::from(&key);
                pubkey.n() == cert_key.n() && pubkey.e() == cert_key.e()
            })
            && openproxy_auth::rsa_keys::cert_serial_is_minimal_der(&cert_pem);
        if reusable {
            return Ok((key_pem, cert_pem));
        }
    }
    let (key_pem, cert_pem) = generate_sp_identity()?;
    // Persist best-effort; a read-only data dir still returns a real
    // cert for this call.
    let _ = std::fs::create_dir_all(dir);
    if std::fs::write(&key_path, &key_pem).is_ok() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o600));
        }
        let _ = std::fs::write(&cert_path, &cert_pem);
    }
    Ok((key_pem, cert_pem))
}

/// Pre-generate/persist the SAML SP identity in the background at
/// server startup (real data dir only). Best-effort: failures are
/// retried synchronously by the first SAML request.
pub fn warm_saml_sp_identity(dir: std::path::PathBuf) {
    std::thread::spawn(move || {
        let _ = persisted_sp_identity(&dir);
    });
}

fn generate_sp_identity() -> Result<(String, String), String> {
    let key = openproxy_auth::rsa_keys::generate_rsa2048()?;
    let key_pem = openproxy_auth::rsa_keys::private_key_pkcs1_pem(&key)?;
    let cert_pem =
        openproxy_auth::rsa_keys::generate_self_signed_cert_pem(&key, "openproxy-saml-sp")?;
    Ok((key_pem, cert_pem))
}

fn saml_base_url(state: &AppState, headers: &HeaderMap) -> (Value, String) {
    let settings = state.store.get_settings().unwrap_or(Value::Null);
    let base_url = openproxy_auth::saml::get_saml_base_url(
        &setting_str(&settings, "baseUrl"),
        std::env::var("BASE_URL").ok().as_deref(),
        std::env::var("NEXT_PUBLIC_BASE_URL").ok().as_deref(),
        headers
            .get("x-forwarded-proto")
            .and_then(|v| v.to_str().ok()),
        headers
            .get("x-forwarded-host")
            .and_then(|v| v.to_str().ok()),
        headers.get("host").and_then(|v| v.to_str().ok()),
        None,
        None,
    );
    (settings, base_url)
}

/// GET /api/auth/saml/start — oracle `saml/start/route.js` +
/// `buildSamlAuthorizeUrl`: AuthnRequest DEFLATE +
/// base64 in the redirect binding, `saml_state` cookie (requestId,
/// 600s). The oracle sends it unsigned (no SP key exists there); here
/// the redirect query is signed rsa-sha256 with the SP key
/// (SAML HTTP-Redirect binding §3.4.4.1) so IdPs can verify it
/// against the metadata cert.
pub async fn saml_start_get(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let (settings, base_url) = saml_base_url(&state, &headers);
    let (entry_point, issuer, cert) = saml_settings(&settings);
    let configured = openproxy_auth::saml::is_saml_configured(json!({
        "samlEntryPoint": entry_point,
        "samlIssuer": issuer,
        "samlCert": cert,
    }))
    .unwrap_or(false);
    if !configured {
        return redirect_with_cookies(
            &openproxy_auth::saml::not_configured_redirect(&base_url),
            &[],
        );
    }
    let entry_point = if entry_point.is_empty() {
        "https://example.com/sso".to_string()
    } else {
        entry_point
    };
    let issuer = if issuer.is_empty() {
        "urn:9router:sp".to_string()
    } else {
        issuer
    };
    let acs_url = format!("{base_url}/api/auth/saml/acs");
    let request_id = format!("_{}", b64url_encode(&random_bytes(16)));
    let issue_instant = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let instant = format_epoch_utc(issue_instant);
    let xml = format!(
        "<samlp:AuthnRequest xmlns:samlp=\"urn:oasis:names:tc:SAML:2.0:protocol\" \
         xmlns:saml=\"urn:oasis:names:tc:SAML:2.0:assertion\" ID=\"{}\" Version=\"2.0\" \
         IssueInstant=\"{}\" Destination=\"{}\" ProtocolBinding=\"urn:oasis:names:tc:SAML:2.0:bindings:HTTP-POST\" \
         AssertionConsumerServiceURL=\"{}\"><saml:Issuer>{}</saml:Issuer>\
         <samlp:NameIDPolicy Format=\"urn:oasis:names:tc:SAML:2.0:nameid-format:emailAddress\" AllowCreate=\"true\"/></samlp:AuthnRequest>",
        xml_escape(&request_id),
        instant,
        xml_escape(&entry_point),
        xml_escape(&acs_url),
        xml_escape(&issuer),
    );
    let deflated = deflate_stored(xml.as_bytes());
    // Redirect binding: standard base64 (not base64url), URL-encoded.
    let encoded = openproxy_auth::rsa_keys::b64_standard(&deflated);
    let separator = if entry_point.contains('?') { '&' } else { '?' };
    let unsigned_query = format!("SAMLRequest={}", form_urlencode(&encoded));
    // Sign `SAMLRequest=…&SigAlg=…` (no RelayState) per redirect binding.
    let sig_alg = "http://www.w3.org/2001/04/xmldsig-more#rsa-sha256";
    let signed_query = format!("{unsigned_query}&SigAlg={}", form_urlencode(sig_alg));
    let redirect_url = match saml_sp_identity(&state, &settings)
        .and_then(|(key_pem, _)| openproxy_auth::rsa_keys::parse_private_key_pem(&key_pem))
        .and_then(|key| openproxy_auth::rsa_keys::sign_sha256(&key, signed_query.as_bytes()))
    {
        Ok(signature) => {
            let sig_b64 = openproxy_auth::rsa_keys::b64_standard(&signature);
            format!(
                "{entry_point}{separator}{signed_query}&Signature={}",
                form_urlencode(&sig_b64)
            )
        }
        Err(e) => {
            return redirect_with_cookies(
                &format!(
                    "{base_url}/login?error={}",
                    encode_uri_component(&format!("SAML SP signing failed: {e}"))
                ),
                &[],
            );
        }
    };
    let secure = oidc_secure_cookie(&headers);
    redirect_with_cookies(
        &redirect_url,
        &[oidc_cookie("saml_state", &request_id, secure, 600)],
    )
}

/// Format epoch seconds as `YYYY-MM-DDTHH:MM:SSZ` (civil-from-days).
fn format_epoch_utc(epoch: u64) -> String {
    let days = (epoch / 86_400) as i64;
    let secs = epoch % 86_400;
    let (h, m, s) = (secs / 3600, (secs % 3600) / 60, secs % 60);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if mo <= 2 { y + 1 } else { y };
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{m:02}:{s:02}Z")
}

/// POST /api/auth/saml/acs — oracle `saml/acs/route.js`: login limiter,
/// InResponseTo check against the `saml_state` cookie
/// XML-DSig validation against the configured IdP
/// cert (`validateSamlResponse`, `saml.js:131-161`), then dashboard
/// session minting with SAML claims and redirect `/dashboard`
/// Failures record a limiter fail and redirect
/// `/login?error=<message>`; a session is never minted unverified.
pub async fn saml_acs_post(
    State(state): State<AppState>,
    peer_ext: Option<axum::extract::Extension<axum::extract::ConnectInfo<std::net::SocketAddr>>>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let (settings, base_url) = saml_base_url(&state, &headers);
    // Login-limiter bucket from the socket peer (ConnectInfo), via
    // the guard-stamped `x-9r-real-ip` when present (the guard
    // strips client-supplied copies and only keeps the header
    // behind peer-token proof, so it cannot be rotated to escape
    // the ACS lockout). No peer (oneshot tests) = loopback bucket.
    let peer_ip = peer_ext
        .as_ref()
        .map(|e| e.0 .0.ip().to_string())
        .unwrap_or_else(|| "127.0.0.1".to_string());
    let stamped = headers
        .get("x-9r-real-ip")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    let ip = openproxy_core::lib_auth::client_ip_from_peer(if stamped.is_empty() {
        &peer_ip
    } else {
        stamped
    });
    if let Ok(lock) = openproxy_core::lib_auth::check_lock(Value::String(ip.clone())) {
        if lock.get("locked").and_then(Value::as_bool).unwrap_or(false) {
            let retry = lock.get("retryAfter").and_then(Value::as_i64).unwrap_or(0);
            return redirect_with_cookies(
                &format!(
                    "{base_url}/login?error={}",
                    encode_uri_component(&format!(
                        "Too many failed attempts. Try again in {retry}s."
                    ))
                ),
                &[clear_cookie("saml_state", oidc_secure_cookie(&headers))],
            );
        }
    }
    let clear = [clear_cookie("saml_state", oidc_secure_cookie(&headers))];
    let fail = |message: &str| -> Response {
        let _ = openproxy_core::lib_auth::record_fail(Value::String(ip.clone()));
        redirect_with_cookies(
            &format!("{base_url}/login?error={}", encode_uri_component(message)),
            &clear,
        )
    };
    let form_text = String::from_utf8_lossy(&body).into_owned();
    let saml_response = form_text
        .split('&')
        .find_map(|pair| {
            let (k, v) = pair.split_once('=')?;
            if k == "SAMLResponse" {
                Some(url_decode_form(v))
            } else {
                None
            }
        })
        .unwrap_or_default();
    if saml_response.is_empty() {
        return fail("saml_missing_response");
    }
    let (entry_point, issuer, cert) = saml_settings(&settings);
    let configured = openproxy_auth::saml::is_saml_configured(json!({
        "samlEntryPoint": entry_point,
        "samlIssuer": issuer,
        "samlCert": cert,
    }))
    .unwrap_or(false);
    if !configured {
        return fail("saml_not_configured");
    }
    // Bound before decoding: parse_xml caps the XML at
    // MAX_SAML_XML_BYTES, but decoding an unbounded base64 field
    // first would allocate ~3/4 of the (128 MiB-capped) body.
    // 2x the XML cap covers base64 expansion plus line wrapping.
    if saml_response.len() > openproxy_auth::saml_dsig::MAX_SAML_XML_BYTES * 2 {
        return fail("SAMLResponse is too large");
    }
    let decoded = match openproxy_auth::rsa_keys::b64_decode_flexible(&saml_response) {
        Some(d) => d,
        None => return fail("SAMLResponse is not valid base64"),
    };
    let xml = match String::from_utf8(decoded) {
        Ok(x) => x,
        Err(_) => return fail("SAMLResponse is not valid UTF-8 XML"),
    };
    // InResponseTo replay check (oracle saml.js:147-155).
    let request_id = cookie_value(&headers, "saml_state").unwrap_or_default();
    if !request_id.is_empty() {
        let in_response_to = ["InResponseTo=\"", "InResponseTo='"]
            .iter()
            .find_map(|pat| {
                let start = xml.find(pat)? + pat.len();
                let quote = pat.chars().last()?;
                let end = xml[start..].find(quote)? + start;
                Some(xml[start..end].to_string())
            });
        if in_response_to.as_deref() != Some(request_id.as_str()) {
            return fail(&format!(
                "InResponseTo mismatch: expected {request_id}, received {}",
                in_response_to.as_deref().unwrap_or("none")
            ));
        }
    }
    let acs_url = format!("{base_url}/api/auth/saml/acs");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    // SP identity doubles as the EncryptedAssertion decryption key
    // (metadata advertises it as the encryption KeyDescriptor).
    // Identity failure must not block plaintext assertions: only
    // encrypted ones then fail, with the precise no-key error.
    let sp_identity = saml_sp_identity(&state, &settings).ok();
    let sp_private_key_pem = sp_identity.as_ref().map(|(key, _)| key.as_str());
    let profile = match openproxy_auth::saml_dsig::validate_saml_response_xml(
        &xml,
        &cert,
        &openproxy_auth::saml_dsig::SamlValidationOptions {
            audience: if issuer.is_empty() {
                "urn:9router:sp"
            } else {
                &issuer
            },
            recipient: &acs_url,
            clock_skew_secs: 60,
            now_epoch_secs: now,
            sp_private_key_pem,
        },
    ) {
        Ok(p) => p,
        Err(e) => return fail(&e),
    };
    let email = openproxy_auth::saml::pick_saml_email(profile.clone(), settings.clone())
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .filter(|v| !v.is_empty());
    let name = openproxy_auth::saml::pick_saml_display_name(profile, settings.clone())
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "SAML user".to_string());
    let _ = openproxy_core::lib_auth::record_success(Value::String(ip.clone()));
    match mint_dashboard_cookie(
        &headers,
        json!({ "saml": true, "samlEmail": email, "samlName": name }),
        &settings,
    )
    .await
    {
        Ok(session_cookie) => {
            let mut cookies = clear.to_vec();
            cookies.push(session_cookie);
            redirect_with_cookies(&format!("{base_url}/dashboard"), &cookies)
        }
        Err(e) => fail(&e),
    }
}

fn url_decode_form(s: &str) -> String {
    let mut out = Vec::new();
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                let h = |c: u8| (c as char).to_digit(16).map(|d| d as u8);
                if let (Some(a), Some(b)) = (h(bytes[i + 1]), h(bytes[i + 2])) {
                    out.push((a << 4) | b);
                    i += 3;
                } else {
                    out.push(bytes[i]);
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// GET /api/auth/saml/metadata — oracle `saml/metadata/route.js` +
/// `generateSamlMetadata`. Unlike the oracle
/// (dummy fallback cert), the KeyDescriptor carries the real SP cert
/// from `saml_sp_identity`; AuthnRequestsSigned="true" because start
/// signs the redirect. Identity failure is a 500 XML error (oracle
/// catch shape), never a dummy cert.
pub async fn saml_metadata_get(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let (settings, base_url) = saml_base_url(&state, &headers);
    let (_entry_point, issuer, _cert) = saml_settings(&settings);
    let issuer = if issuer.is_empty() {
        "urn:9router:sp".to_string()
    } else {
        issuer
    };
    let cert_pem = match saml_sp_identity(&state, &settings) {
        Ok((_, cert)) => cert,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                [(axum::http::header::CONTENT_TYPE, "application/xml")],
                format!(
                    "<?xml version=\"1.0\"?><Error>{}</Error>",
                    xml_escape(&format!("Failed to generate metadata: {e}"))
                ),
            )
                .into_response();
        }
    };
    let cert_body = openproxy_auth::rsa_keys::cert_pem_body(&cert_pem);
    let acs_url = format!("{base_url}/api/auth/saml/acs");
    let xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <md:EntityDescriptor xmlns:md=\"urn:oasis:names:tc:SAML:2.0:metadata\" entityID=\"{issuer}\">\n\
         <md:SPSSODescriptor AuthnRequestsSigned=\"true\" WantAssertionsSigned=\"true\" protocolSupportEnumeration=\"urn:oasis:names:tc:SAML:2.0:protocol\">\n\
         <md:KeyDescriptor use=\"signing\"><ds:KeyInfo xmlns:ds=\"http://www.w3.org/2000/09/xmldsig#\"><ds:X509Data><ds:X509Certificate>{cert}</ds:X509Certificate></ds:X509Data></ds:KeyInfo></md:KeyDescriptor>\n\
         <md:KeyDescriptor use=\"encryption\"><ds:KeyInfo xmlns:ds=\"http://www.w3.org/2000/09/xmldsig#\"><ds:X509Data><ds:X509Certificate>{cert}</ds:X509Certificate></ds:X509Data></ds:KeyInfo></md:KeyDescriptor>\n\
         <md:NameIDFormat>urn:oasis:names:tc:SAML:2.0:nameid-format:emailAddress</md:NameIDFormat>\n\
         <md:AssertionConsumerService Binding=\"urn:oasis:names:tc:SAML:2.0:bindings:HTTP-POST\" Location=\"{acs}\" index=\"0\" isDefault=\"true\"/>\n\
         <md:SingleLogoutService Binding=\"urn:oasis:names:tc:SAML:2.0:bindings:HTTP-Redirect\" Location=\"{acs}\"/>\n\
         </md:SPSSODescriptor>\n\
         </md:EntityDescriptor>\n",
        issuer = xml_escape(&issuer),
        cert = cert_body,
        acs = xml_escape(&acs_url),
    );
    (
        StatusCode::OK,
        [
            (axum::http::header::CONTENT_TYPE, "application/xml"),
            (axum::http::header::CACHE_CONTROL, "no-cache"),
        ],
        xml,
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn headers_with_host(host: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert("host", HeaderValue::from_str(host).unwrap());
        h
    }

    #[test]
    fn persisted_sp_identity_regenerates_mismatched_pair() {
        // A torn/crashed first write can leave key A next to cert
        // B; serving that pair makes metadata advertise a cert
        // that does not match the signing/decryption key.
        let dir = std::env::temp_dir().join(format!(
            "openproxy-saml-sp-mismatch-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let key_a = openproxy_auth::rsa_keys::generate_rsa2048().unwrap();
        let key_b = openproxy_auth::rsa_keys::generate_rsa2048().unwrap();
        let key_a_pem = openproxy_auth::rsa_keys::private_key_pkcs1_pem(&key_a).unwrap();
        let cert_b_pem =
            openproxy_auth::rsa_keys::generate_self_signed_cert_pem(&key_b, "openproxy-saml-sp")
                .unwrap();
        std::fs::write(dir.join("saml-sp-key.pem"), &key_a_pem).unwrap();
        std::fs::write(dir.join("saml-sp-cert.pem"), &cert_b_pem).unwrap();

        let (key_pem, cert_pem) = persisted_sp_identity(&dir).unwrap();
        assert_ne!(cert_pem, cert_b_pem, "mismatched cert regenerated");
        use rsa::traits::PublicKeyParts as _;
        let key = openproxy_auth::rsa_keys::parse_private_key_pem(&key_pem).unwrap();
        let cert_key = openproxy_auth::rsa_keys::rsa_pubkey_from_cert_or_key(&cert_pem).unwrap();
        let pubkey = rsa::PublicKey::from(&key);
        assert_eq!(pubkey.n(), cert_key.n());
        assert_eq!(pubkey.e(), cert_key.e());
        assert!(openproxy_auth::rsa_keys::cert_serial_is_minimal_der(
            &cert_pem
        ));
        // Second load reuses the healed pair verbatim.
        let (key_pem2, cert_pem2) = persisted_sp_identity(&dir).unwrap();
        assert_eq!((key_pem, cert_pem), (key_pem2, cert_pem2));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn oidc_validation_requires_issuer() {
        let body = json!({"clientId": "cid"});
        let err =
            validate_oidc_test_input(&body, &json!({}), &headers_with_host("localhost:20128"))
                .unwrap_err();
        assert_eq!(err.status(), StatusCode::BAD_REQUEST);
    }

    #[test]
    fn oidc_validation_requires_client_id() {
        let body = json!({"issuerUrl": "https://issuer.example.com"});
        let err =
            validate_oidc_test_input(&body, &json!({}), &headers_with_host("localhost:20128"))
                .unwrap_err();
        assert_eq!(err.status(), StatusCode::BAD_REQUEST);
    }

    #[test]
    fn oidc_validation_builds_redirect_and_defaults_scopes() {
        let body = json!({"issuerUrl": "https://issuer.example.com/", "clientId": "cid"});
        let (issuer, client_id, scopes, secret, redirect) =
            validate_oidc_test_input(&body, &json!({}), &headers_with_host("localhost:20128"))
                .unwrap();
        assert_eq!(issuer, "https://issuer.example.com/");
        assert_eq!(client_id, "cid");
        assert_eq!(scopes, "openid profile email");
        assert_eq!(secret, "");
        assert_eq!(redirect, "http://localhost:20128/api/auth/oidc/callback");
    }

    #[test]
    fn oidc_validation_prefers_body_secret_when_present() {
        let body = json!({"issuerUrl": "https://i", "clientId": "c", "clientSecret": "  s  "});
        let (_issuer, _cid, _scopes, secret, _redirect) = validate_oidc_test_input(
            &body,
            &json!({"oidcClientSecret": "stored"}),
            &headers_with_host("h"),
        )
        .unwrap();
        assert_eq!(secret, "s");
    }

    #[test]
    fn oidc_validation_stored_secret_only_for_stored_issuer() {
        // Regression: omitting clientSecret used to fall back to the
        // stored secret for ANY caller-supplied issuer, and the
        // secret is POSTed to that issuer's discovered token
        // endpoint — a different issuer must get no stored secret.
        let settings = json!({
            "oidcIssuerUrl": "https://idp.example.com/",
            "oidcClientId": "cid",
            "oidcClientSecret": "stored-secret",
        });
        let body = json!({"issuerUrl": "https://attacker.example.com"});
        let (_i, _c, _s, secret, _r) =
            validate_oidc_test_input(&body, &settings, &headers_with_host("h")).unwrap();
        assert_eq!(secret, "");
        // Same issuer (trailing-slash / host-case spelling) keeps
        // the stored-secret probe the settings UI relies on.
        let body = json!({"issuerUrl": "https://IDP.example.com"});
        let (_i, _c, _s, secret, _r) =
            validate_oidc_test_input(&body, &settings, &headers_with_host("h")).unwrap();
        assert_eq!(secret, "stored-secret");
        // Issuer omitted entirely falls back to the stored issuer
        // and its secret together.
        let body = json!({});
        let (issuer, _c, _s, secret, _r) =
            validate_oidc_test_input(&body, &settings, &headers_with_host("h")).unwrap();
        assert_eq!(issuer, "https://idp.example.com/");
        assert_eq!(secret, "stored-secret");
    }

    #[test]
    fn saml_validation_requires_entry_point() {
        let body = json!({"samlIssuer": "i", "samlCert": "-----BEGIN CERTIFICATE-----\nabc\n-----END CERTIFICATE-----"});
        let err = validate_saml_test_input(&body, &json!({}), &headers_with_host("localhost"))
            .unwrap_err();
        assert_eq!(err.status(), StatusCode::BAD_REQUEST);
    }

    #[test]
    fn saml_validation_rejects_bad_url() {
        let body = json!({"samlEntryPoint": "not a url", "samlIssuer": "i", "samlCert": "-----BEGIN CERTIFICATE-----\nabc\n-----END CERTIFICATE-----"});
        let err = validate_saml_test_input(&body, &json!({}), &headers_with_host("localhost"))
            .unwrap_err();
        assert_eq!(err.status(), StatusCode::BAD_REQUEST);
    }

    #[test]
    fn saml_validation_requires_cert() {
        let body = json!({"samlEntryPoint": "https://idp.example.com/sso", "samlIssuer": "i"});
        let err = validate_saml_test_input(&body, &json!({}), &headers_with_host("localhost"))
            .unwrap_err();
        assert_eq!(err.status(), StatusCode::BAD_REQUEST);
    }

    #[test]
    fn saml_validation_rejects_bad_cert() {
        // `formatX509Certificate` strips everything outside the base64
        // alphabet; a cert with no base64-ish characters left formats to
        // an empty string (oracle `route.js` 400 "Invalid ... format").
        let body = json!({"samlEntryPoint": "https://idp.example.com/sso", "samlIssuer": "i", "samlCert": "!!!"});
        let err = validate_saml_test_input(&body, &json!({}), &headers_with_host("localhost"))
            .unwrap_err();
        assert_eq!(err.status(), StatusCode::BAD_REQUEST);
    }

    #[test]
    fn saml_validation_accepts_valid_shape() {
        let body = json!({
            "samlEntryPoint": "https://idp.example.com/sso",
            "samlIssuer": "urn:my-sp",
            "samlCert": "-----BEGIN CERTIFICATE-----\nQUJD\n-----END CERTIFICATE-----"
        });
        let (entry, issuer, formatted, acs, meta) =
            validate_saml_test_input(&body, &json!({}), &headers_with_host("localhost:20128"))
                .unwrap();
        assert_eq!(entry, "https://idp.example.com/sso");
        assert_eq!(issuer, "urn:my-sp");
        assert!(formatted.contains("BEGIN CERTIFICATE"));
        assert_eq!(acs, "http://localhost:20128/api/auth/saml/acs");
        assert_eq!(meta, "http://localhost:20128/api/auth/saml/metadata");
    }

    #[test]
    fn secret_probe_skips_when_no_secret() {
        let (tested, valid, msg) = oidc_secret_probe_skipped();
        assert!(!tested);
        assert_eq!(valid, None);
        assert!(msg.contains("skipped"));
    }

    #[tokio::test]
    async fn probe_oidc_client_secret_skips_empty() {
        let (tested, valid, msg) =
            probe_oidc_client_secret("https://issuer.example/token", "cid", "", "https://app/cb")
                .await
                .unwrap();
        assert!(!tested);
        assert_eq!(valid, None);
        assert!(msg.contains("skipped"));
    }

    #[tokio::test]
    async fn password_post_requires_min_length_and_updates_hash() {
        let store =
            std::sync::Arc::new(openproxy_db::sqlite_store::SqliteStore::open_in_memory().unwrap());
        let state = AppState {
            store: store.clone(),
            data_dir: None,
        };
        // Too short -> 400.
        let resp = password_post(State(state.clone()), Json(json!({"newPassword": "short"}))).await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        // First set (no stored hash) succeeds and persists a usable hash.
        let resp = password_post(
            State(state.clone()),
            Json(json!({"newPassword": "new-secret-123"})),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let settings = store.get_settings().unwrap();
        let hash = settings.get("password").and_then(Value::as_str).unwrap();
        assert!(openproxy_auth::password::verify_password(
            "new-secret-123",
            hash
        ));
        // First set does not bump the epoch (still 0, pre-epoch
        // sessions without an epoch claim remain valid).
        assert_eq!(current_token_epoch(&settings), 0);
        assert!(session_epoch_valid(&json!({}), &settings));
        assert!(session_epoch_valid(
            &with_session_epoch(json!({}), &settings),
            &settings
        ));

        // Rotation with the correct current password bumps the
        // epoch and invalidates epoch-0 / claim-less sessions.
        let resp = password_post(
            State(state),
            Json(json!({"currentPassword": "new-secret-123",
                        "newPassword": "rotated-secret-456"})),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["sessionsInvalidated"], true, "{body}");
        let settings = store.get_settings().unwrap();
        assert_eq!(current_token_epoch(&settings), 1);
        assert!(!session_epoch_valid(&json!({}), &settings));
        assert!(!session_epoch_valid(&json!({"epoch": 0}), &settings));
        assert!(session_epoch_valid(&json!({"epoch": 1}), &settings));
        assert_eq!(
            with_session_epoch(json!({"oidc": true}), &settings)["epoch"],
            1
        );
    }

    #[test]
    fn persisted_sp_identity_generates_once_and_reloads() {
        let dir =
            std::env::temp_dir().join(format!("openproxy-saml-sp-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let first = persisted_sp_identity(&dir).expect("generate");
        assert!(first.0.contains("PRIVATE KEY"), "key pem");
        assert!(first.1.contains("CERTIFICATE"), "cert pem");
        assert!(dir.join("saml-sp-key.pem").exists());
        assert!(dir.join("saml-sp-cert.pem").exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.join("saml-sp-key.pem"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600, "key file mode");
        }
        let second = persisted_sp_identity(&dir).expect("reload");
        assert_eq!(first, second, "identity must be stable across calls");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
