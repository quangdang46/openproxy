//! OIDC ID-token (JWS) verification — the `jose` `jwtVerify` equivalent
//! for oracle `verifyOidcIdToken` (`js/9router/src/lib/auth/oidc.js:196-209`:
//! `createRemoteJWKSet(jwksUri)` + `jwtVerify(idToken, jwks, { issuer,
//! audience, nonce })`).
//!
//! Round 2 verified RS256 only (in `openproxy-core`). The oracle passes
//! no `algorithms` allowlist to `jose`, so any asymmetric alg the IdP's
//! JWKS advertises is accepted there. This module implements, in Rust:
//!
//! - `RS256` / `RS384` / `RS512` — RSASSA-PKCS1-v1_5 (JWK `kty=RSA`)
//! - `PS256` / `PS384` / `PS512` — RSASSA-PSS, MGF1 with the same hash,
//!   salt length = hash length (RFC 7518 §3.5)
//! - `ES256` — ECDSA P-256 + SHA-256 (JWK `kty=EC`, `crv=P-256`);
//!   implemented over `num_bigint::BigUint` because no `p256`/`ecdsa` crate is
//!   in the offline registry. Verification inputs are all public, so
//!   the non-constant-time affine arithmetic leaks nothing secret.
//! - `ES384` — ECDSA P-384 + SHA-384 (JWK `kty=EC`, `crv=P-384`,
//!   48-byte coordinates, 96-byte `r||s`) and `EdDSA` — Ed25519
//!   (JWK `kty=OKP`, `crv=Ed25519`, 32-byte `x`, 64-byte signature),
//!   both verified with `ring` (already in the lockfile via rustls).
//! - `ES512` — ECDSA P-521 + SHA-512 (JWK `kty=EC`, `crv=P-521`,
//!   66-byte coordinates, 132-byte `r||s`), verified with the
//!   RustCrypto `p521` crate (`ring` has no P-521).
//! - `EdDSA` — Ed448 (JWK `kty=OKP`, `crv=Ed448`, 57-byte `x`,
//!   114-byte signature, pure Ed448 per RFC 8032 §5.2 / RFC 8410),
//!   verified with the RustCrypto `ed448-goldilocks` crate (`ring`
//!   has no Ed448). The curve is selected by the JWK `crv` only:
//!   an Ed25519 key never verifies as Ed448 or vice versa.
//! - `HS256` / `HS384` / `HS512` — HMAC with the OIDC `client_secret`
//!   as the key (OIDC Core §3.1.3.7 / RFC 7518 §3.2: the client secret
//!   is the HMAC key for symmetric ID-token signing), or a JWK `kty=oct`
//!   key when the JWKS carries one.
//!
//! Alg-confusion defenses (the point of the exercise):
//! - `alg=none` and unknown algs are rejected outright.
//! - The key family must match the alg family: an RSA/EC public key is
//!   never used as an HMAC secret, and an `oct`/client-secret key is
//!   never used for RSA/EC verification. A token claiming `HS256`
//!   whose `kid` names an RSA JWK is rejected, not reinterpreted.
//! - `kid`, when present, must name a key of the right family.
//! - Unknown `crit` header extensions are rejected (RFC 7515 §4.3).
//! - When the discovery document advertises
//!   `id_token_signing_alg_values_supported`, the token alg must be in
//!   it (enforced by the caller passing `allowed_algs`).
//!
//! Claims: `iss` exact match, `aud` (string or array) contains the
//! client id, `azp` (when present, or when `aud` is multi-valued) must
//! equal the client id, `nonce` exact match, `exp`/`nbf` checked when
//! present (matching `jose` defaults: no clock tolerance).

use num_bigint::BigUint;
use serde_json::Value;
use sha2::Digest as _;

use crate::rsa_keys::b64_decode_flexible;

/// Options mirroring oracle `jwtVerify(idToken, jwks, {issuer, audience, nonce})`.
#[derive(Debug, Clone, Default)]
pub struct OidcVerifyOptions<'a> {
    pub issuer: Option<&'a str>,
    pub audience: Option<&'a str>,
    pub nonce: Option<&'a str>,
    /// HMAC key for HS* algs: the OIDC client secret. `None`/empty
    /// disables HS* unless the JWKS carries an `oct` key.
    pub client_secret: Option<&'a str>,
    /// Discovery `id_token_signing_alg_values_supported`, when known.
    /// Empty = not advertised, no restriction beyond the supported set.
    pub allowed_algs: &'a [&'a str],
    /// Injectable clock (epoch seconds); `None` = system time.
    pub now_epoch_secs: Option<i64>,
}

/// Largest accepted ID token. Real tokens are 1-4 KB (many-claim
/// enterprise tokens reach tens of KB); bounding the input bounds
/// decode/verify work on an unauthenticated callback parameter.
pub const MAX_ID_TOKEN_BYTES: usize = 128 * 1024;
/// Most JWKS keys considered per verification. A no-`kid` token is
/// tried against every candidate, so an unbounded key set (hostile
/// or compromised discovery/JWKS endpoint) multiplies RSA/EC
/// verification cost per login attempt.
pub const MAX_JWKS_KEYS: usize = 64;

const SUPPORTED_ALGS: &[&str] = &[
    "RS256", "RS384", "RS512", "PS256", "PS384", "PS512", "ES256", "ES384", "ES512", "EdDSA",
    "HS256", "HS384", "HS512",
];

fn b64url_decode(s: &str) -> Option<Vec<u8>> {
    // JWS segments are base64url without padding; reject anything else
    // rather than accepting standard-base64 lookalikes.
    if s.is_empty()
        || !s
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return None;
    }
    b64_decode_flexible(s)
}

fn hash_for_alg(alg: &str, data: &[u8]) -> Vec<u8> {
    match &alg[2..] {
        "384" => sha2::Sha384::digest(data).to_vec(),
        "512" => sha2::Sha512::digest(data).to_vec(),
        _ => sha2::Sha256::digest(data).to_vec(),
    }
}

/// HMAC (RFC 2104) over SHA-256/384/512. Key = client secret bytes.
fn hmac(alg: &str, key: &[u8], data: &[u8]) -> Vec<u8> {
    let block_len = if alg.ends_with("256") { 64 } else { 128 };
    let mut key_block = vec![0u8; block_len];
    if key.len() > block_len {
        let hashed = hash_for_alg(alg, key);
        key_block[..hashed.len()].copy_from_slice(&hashed);
    } else {
        key_block[..key.len()].copy_from_slice(key);
    }
    let ipad: Vec<u8> = key_block.iter().map(|b| b ^ 0x36).collect();
    let opad: Vec<u8> = key_block.iter().map(|b| b ^ 0x5c).collect();
    let mut inner = ipad;
    inner.extend_from_slice(data);
    let inner_hash = hash_for_alg(alg, &inner);
    let mut outer = opad;
    outer.extend_from_slice(&inner_hash);
    hash_for_alg(alg, &outer)
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b) {
        diff |= x ^ y;
    }
    diff == 0
}

// ---------------------------------------------------------------------------
// ES256 (ECDSA over NIST P-256), verification only.
// Curve: y^2 = x^3 - 3x + b (mod p), FIPS 186-4 / SEC 2.
// ---------------------------------------------------------------------------

fn p256_params() -> (BigUint, BigUint, BigUint, BigUint, BigUint) {
    let hex = |s: &str| BigUint::parse_bytes(s.as_bytes(), 16).expect("constant");
    (
        // p
        hex("ffffffff00000001000000000000000000000000ffffffffffffffffffffffff"),
        // b
        hex("5ac635d8aa3a93e7b3ebbd55769886bc651d06b0cc53b0f63bce3c3e27d2604b"),
        // n (group order)
        hex("ffffffff00000000ffffffffffffffffbce6faada7179e84f3b9cac2fc632551"),
        // Gx
        hex("6b17d1f2e12c4247f8bce6e563a440f277037d812deb33a0f4a13945d898c296"),
        // Gy
        hex("4fe342e2fe1a7f9b8ee7eb4a7c0f9e162bce33576b315ececbb6406837bf51f5"),
    )
}

type EcPoint = Option<(BigUint, BigUint)>; // None = point at infinity

fn mod_sub(a: &BigUint, b: &BigUint, p: &BigUint) -> BigUint {
    if a >= b { (a - b) % p } else { (a + p - b) % p }
}

fn mod_inv(a: &BigUint, prime: &BigUint) -> Option<BigUint> {
    if a % prime == BigUint::from(0u32) {
        return None;
    }
    // Fermat: a^(prime-2) mod prime (p and n are both prime).
    Some(a.modpow(&(prime - BigUint::from(2u32)), prime))
}

fn ec_add(p1: &EcPoint, p2: &EcPoint, p: &BigUint) -> EcPoint {
    let (x1, y1) = match p1 {
        None => return p2.clone(),
        Some(v) => v,
    };
    let (x2, y2) = match p2 {
        None => return p1.clone(),
        Some(v) => v,
    };
    let three = BigUint::from(3u32);
    let slope = if x1 == x2 {
        if mod_sub(y1, y2, p) != BigUint::from(0u32) || *y1 == BigUint::from(0u32) {
            return None; // P + (-P), or doubling a y=0 point
        }
        // (3x1^2 - 3) / 2y1   [a = -3 for P-256]
        let num = mod_sub(&(&three * x1 * x1 % p), &three, p);
        let den = mod_inv(&((y1 * BigUint::from(2u32)) % p), p)?;
        num * den % p
    } else {
        let num = mod_sub(y2, y1, p);
        let den = mod_inv(&mod_sub(x2, x1, p), p)?;
        num * den % p
    };
    let x3 = mod_sub(&mod_sub(&(&slope * &slope % p), x1, p), x2, p);
    let y3 = mod_sub(&(&slope * mod_sub(x1, &x3, p) % p), y1, p);
    Some((x3, y3))
}

fn ec_mul(k: &BigUint, point: &EcPoint, p: &BigUint) -> EcPoint {
    let mut result: EcPoint = None;
    let mut addend = point.clone();
    let bytes = k.to_bytes_be();
    let bits = k.bits() as usize;
    for i in 0..bits {
        let byte = bytes[bytes.len() - 1 - i / 8];
        if (byte >> (i % 8)) & 1 == 1 {
            result = ec_add(&result, &addend, p);
        }
        addend = ec_add(&addend, &addend, p);
    }
    result
}

fn ec_on_curve(x: &BigUint, y: &BigUint, p: &BigUint, b: &BigUint) -> bool {
    if x >= p || y >= p {
        return false;
    }
    let lhs = y * y % p;
    let rhs = (x * x % p * x % p + p - (BigUint::from(3u32) * x % p) + b) % p;
    lhs == rhs
}

/// Verify an ES256 JWS signature (`r || s`, 64 bytes) over `signing_input`
/// with the JWK EC point (`x`, `y` big-endian, 32 bytes each).
pub fn verify_es256(
    x_bytes: &[u8],
    y_bytes: &[u8],
    signing_input: &[u8],
    signature: &[u8],
) -> Result<(), String> {
    if signature.len() != 64 {
        return Err("ES256 signature must be 64 bytes (r||s)".into());
    }
    if x_bytes.len() > 32 || y_bytes.len() > 32 {
        return Err("ES256 JWK coordinates must be 32 bytes".into());
    }
    let (p, b, n, gx, gy) = p256_params();
    let qx = BigUint::from_bytes_be(x_bytes);
    let qy = BigUint::from_bytes_be(y_bytes);
    if !ec_on_curve(&qx, &qy, &p, &b) {
        return Err("ES256 JWK point is not on P-256".into());
    }
    let r = BigUint::from_bytes_be(&signature[..32]);
    let s = BigUint::from_bytes_be(&signature[32..]);
    let zero = BigUint::from(0u32);
    if r == zero || r >= n || s == zero || s >= n {
        return Err("ES256 signature r/s out of range".into());
    }
    let e = BigUint::from_bytes_be(&sha2::Sha256::digest(signing_input));
    let w = mod_inv(&s, &n).ok_or("ES256 s not invertible")?;
    let u1 = &e * &w % &n;
    let u2 = &r * &w % &n;
    let point = ec_add(
        &ec_mul(&u1, &Some((gx, gy)), &p),
        &ec_mul(&u2, &Some((qx, qy)), &p),
        &p,
    );
    let (px, _) = point.ok_or("ES256 verification point at infinity")?;
    if px % &n == r {
        Ok(())
    } else {
        Err("ES256 signature verification failed".into())
    }
}

/// Verify an ES384 JWS signature (`r || s`, 96 bytes) over
/// `signing_input` with the JWK EC point (`x`, `y` big-endian,
/// 48 bytes each; shorter coordinates are left-padded, longer are
/// rejected). `ring` validates the point is on P-384.
pub fn verify_es384(
    x_bytes: &[u8],
    y_bytes: &[u8],
    signing_input: &[u8],
    signature: &[u8],
) -> Result<(), String> {
    if signature.len() != 96 {
        return Err("ES384 signature must be 96 bytes (r||s)".into());
    }
    if x_bytes.len() > 48 || y_bytes.len() > 48 || x_bytes.is_empty() || y_bytes.is_empty() {
        return Err("ES384 JWK coordinates must be 48 bytes".into());
    }
    // ring wants the SEC 1 uncompressed point: 0x04 || x || y.
    let mut point = Vec::with_capacity(97);
    point.push(0x04);
    point.extend(std::iter::repeat_n(0u8, 48 - x_bytes.len()));
    point.extend_from_slice(x_bytes);
    point.extend(std::iter::repeat_n(0u8, 48 - y_bytes.len()));
    point.extend_from_slice(y_bytes);
    ring::signature::UnparsedPublicKey::new(&ring::signature::ECDSA_P384_SHA384_FIXED, &point)
        .verify(signing_input, signature)
        .map_err(|_| "ES384 signature verification failed".to_string())
}

/// Verify an EdDSA (Ed25519) JWS signature (64 bytes) over
/// `signing_input` with the JWK OKP public key (`x`, 32 bytes).
/// `ring` rejects small-order / non-canonical public keys and
/// signatures per RFC 8032 strict verification.
pub fn verify_eddsa(x_bytes: &[u8], signing_input: &[u8], signature: &[u8]) -> Result<(), String> {
    if x_bytes.len() != 32 {
        return Err("EdDSA JWK x must be 32 bytes (Ed25519)".into());
    }
    if signature.len() != 64 {
        return Err("EdDSA signature must be 64 bytes".into());
    }
    ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, x_bytes)
        .verify(signing_input, signature)
        .map_err(|_| "EdDSA signature verification failed".to_string())
}

/// Verify an ES512 JWS signature (`r || s`, 132 bytes) over
/// `signing_input` with the JWK EC point (`x`, `y` big-endian,
/// 66 bytes each; shorter coordinates are left-padded, longer are
/// rejected). `p521` validates the point is on P-521 (and not the
/// identity) and that `r`/`s` are in `[1, n-1]`.
pub fn verify_es512(
    x_bytes: &[u8],
    y_bytes: &[u8],
    signing_input: &[u8],
    signature: &[u8],
) -> Result<(), String> {
    use p521::ecdsa::signature::Verifier as _;
    if signature.len() != 132 {
        return Err("ES512 signature must be 132 bytes (r||s)".into());
    }
    if x_bytes.len() > 66 || y_bytes.len() > 66 || x_bytes.is_empty() || y_bytes.is_empty() {
        return Err("ES512 JWK coordinates must be 66 bytes".into());
    }
    // SEC 1 uncompressed point: 0x04 || x || y (66 bytes each).
    let mut point = Vec::with_capacity(133);
    point.push(0x04);
    point.extend(std::iter::repeat_n(0u8, 66 - x_bytes.len()));
    point.extend_from_slice(x_bytes);
    point.extend(std::iter::repeat_n(0u8, 66 - y_bytes.len()));
    point.extend_from_slice(y_bytes);
    let key = p521::ecdsa::VerifyingKey::from_sec1_bytes(&point)
        .map_err(|_| "ES512 JWK point is not on P-521".to_string())?;
    let sig = p521::ecdsa::Signature::from_slice(signature)
        .map_err(|_| "ES512 signature r/s out of range".to_string())?;
    key.verify(signing_input, &sig)
        .map_err(|_| "ES512 signature verification failed".to_string())
}

/// Verify an EdDSA (Ed448) JWS signature (114 bytes) over
/// `signing_input` with the JWK OKP public key (`x`, 57 bytes):
/// pure Ed448, empty context, no pre-hash (RFC 8032 §5.2).
///
/// Strictness, mirroring `ring`'s Ed25519 verification: the public
/// key and the signature `R` component must decode to on-curve,
/// non-identity, torsion-free points (no small-order keys), and
/// `ed448-goldilocks` additionally rejects a non-canonical or zero
/// `S` and checks the cofactorless equation `[S]B = R + [k]A`.
pub fn verify_ed448(x_bytes: &[u8], signing_input: &[u8], signature: &[u8]) -> Result<(), String> {
    use ed448_goldilocks::elliptic_curve::Group as _;
    if x_bytes.len() != 57 {
        return Err("EdDSA JWK x must be 57 bytes (Ed448)".into());
    }
    if signature.len() != 114 {
        return Err("EdDSA signature must be 114 bytes (Ed448)".into());
    }
    // Canonical point encoding (RFC 8032 §5.2.2): little-endian
    // y < p = 2^448 - 2^224 - 1 in the first 56 bytes, and only the
    // x sign bit may be set in the 57th. The crate's decompression
    // reduces y mod p and ignores the spare bits, so check here.
    fn canonical(enc: &[u8]) -> bool {
        if enc[56] & 0x7f != 0 {
            return false;
        }
        // p in little-endian: 28×0xff, 0xfe, 27×0xff.
        for i in (0..56).rev() {
            let p_byte = if i == 28 { 0xfe } else { 0xff };
            if enc[i] != p_byte {
                return enc[i] < p_byte;
            }
        }
        false // y == p
    }
    if !canonical(x_bytes) {
        return Err("Ed448 JWK point encoding is not canonical".into());
    }
    if !canonical(&signature[..57]) {
        return Err("Ed448 signature R encoding is not canonical".into());
    }
    let mut key_bytes = [0u8; 57];
    key_bytes.copy_from_slice(x_bytes);
    let key = ed448_goldilocks::VerifyingKey::from_bytes(&key_bytes)
        .map_err(|_| "Ed448 JWK point is not on Curve448".to_string())?;
    // from_bytes already rejects the identity; reject any remaining
    // small-order / torsion component in the public key.
    if !bool::from(key.to_edwards().is_torsion_free()) {
        return Err("Ed448 JWK point has a torsion component".into());
    }
    // Same checks for the signature's R component.
    let mut r_bytes = [0u8; 57];
    r_bytes.copy_from_slice(&signature[..57]);
    let r_point = ed448_goldilocks::CompressedEdwardsY(r_bytes)
        .decompress()
        .into_option()
        .map(|point| point.to_edwards())
        .ok_or("Ed448 signature R is not on Curve448".to_string())?;
    if bool::from(r_point.is_identity()) || !bool::from(r_point.is_torsion_free()) {
        return Err("Ed448 signature R has a torsion component".into());
    }
    let sig = ed448_goldilocks::Signature::try_from(signature)
        .map_err(|_| "Ed448 signature is malformed".to_string())?;
    key.verify_raw(&sig, signing_input)
        .map_err(|_| "Ed448 signature verification failed".to_string())
}

// ---------------------------------------------------------------------------
// JWK selection + per-family verification
// ---------------------------------------------------------------------------

fn jwk_usable_for_sig(jwk: &Value) -> bool {
    if let Some(use_) = jwk.get("use").and_then(Value::as_str)
        && use_ != "sig"
    {
        return false;
    }
    if let Some(ops) = jwk.get("key_ops").and_then(Value::as_array)
        && !ops.iter().any(|o| o.as_str() == Some("verify"))
    {
        return false;
    }
    true
}

fn verify_with_jwk(
    alg: &str,
    jwk: &Value,
    signing_input: &[u8],
    signature: &[u8],
) -> Result<(), String> {
    let kty = jwk.get("kty").and_then(Value::as_str).unwrap_or("");
    // A JWK that pins its own alg must agree with the token header.
    if let Some(jwk_alg) = jwk.get("alg").and_then(Value::as_str)
        && jwk_alg != alg
    {
        return Err(format!("JWK alg {jwk_alg} does not match token alg {alg}"));
    }
    match alg {
        "RS256" | "RS384" | "RS512" | "PS256" | "PS384" | "PS512" => {
            if kty != "RSA" {
                return Err(format!("alg {alg} requires an RSA JWK, found kty={kty}"));
            }
            let n = b64url_decode(jwk.get("n").and_then(Value::as_str).unwrap_or_default())
                .ok_or("invalid base64url in JWK n")?;
            let e = b64url_decode(jwk.get("e").and_then(Value::as_str).unwrap_or_default())
                .ok_or("invalid base64url in JWK e")?;
            // Bound verification work (see MAX_JWKS_KEYS): cap the
            // modulus at 8192 bits and the exponent at 64 bits —
            // far above real IdP keys, far below CPU-DoS sizes.
            if n.is_empty() || n.len() > 1024 || e.is_empty() || e.len() > 8 {
                return Err("invalid RSA JWK: key size out of bounds".into());
            }
            let pubkey = rsa::PublicKey::new(
                rsa::BoxedUint::from_be_slice_vartime(&n),
                rsa::BoxedUint::from_be_slice_vartime(&e),
            )
            .map_err(|e| format!("invalid RSA JWK: {e}"))?;
            let digest = hash_for_alg(alg, signing_input);
            let result = match alg {
                "RS256" => pubkey.verify(
                    rsa::pkcs1v15::Pkcs1v15Sign::new::<rsa::sha2::Sha256>(),
                    &digest,
                    signature,
                ),
                "RS384" => pubkey.verify(
                    rsa::pkcs1v15::Pkcs1v15Sign::new::<rsa::sha2::Sha384>(),
                    &digest,
                    signature,
                ),
                "RS512" => pubkey.verify(
                    rsa::pkcs1v15::Pkcs1v15Sign::new::<rsa::sha2::Sha512>(),
                    &digest,
                    signature,
                ),
                // PSS salt length = hash length (RFC 7518 §3.5); the
                // `rsa` verifier checks the encoded salt length matches.
                "PS256" => pubkey.verify(rsa::Pss::<rsa::sha2::Sha256>::new(), &digest, signature),
                "PS384" => pubkey.verify(rsa::Pss::<rsa::sha2::Sha384>::new(), &digest, signature),
                _ => pubkey.verify(rsa::Pss::<rsa::sha2::Sha512>::new(), &digest, signature),
            };
            result.map_err(|_| format!("{alg} signature verification failed"))
        }
        "ES256" => {
            if kty != "EC" {
                return Err(format!("alg ES256 requires an EC JWK, found kty={kty}"));
            }
            if jwk.get("crv").and_then(Value::as_str) != Some("P-256") {
                return Err("alg ES256 requires crv=P-256".into());
            }
            let x = b64url_decode(jwk.get("x").and_then(Value::as_str).unwrap_or_default())
                .ok_or("invalid base64url in JWK x")?;
            let y = b64url_decode(jwk.get("y").and_then(Value::as_str).unwrap_or_default())
                .ok_or("invalid base64url in JWK y")?;
            verify_es256(&x, &y, signing_input, signature)
        }
        "ES384" => {
            if kty != "EC" {
                return Err(format!("alg ES384 requires an EC JWK, found kty={kty}"));
            }
            if jwk.get("crv").and_then(Value::as_str) != Some("P-384") {
                return Err("alg ES384 requires crv=P-384".into());
            }
            let x = b64url_decode(jwk.get("x").and_then(Value::as_str).unwrap_or_default())
                .ok_or("invalid base64url in JWK x")?;
            let y = b64url_decode(jwk.get("y").and_then(Value::as_str).unwrap_or_default())
                .ok_or("invalid base64url in JWK y")?;
            verify_es384(&x, &y, signing_input, signature)
        }
        "ES512" => {
            if kty != "EC" {
                return Err(format!("alg ES512 requires an EC JWK, found kty={kty}"));
            }
            if jwk.get("crv").and_then(Value::as_str) != Some("P-521") {
                return Err("alg ES512 requires crv=P-521".into());
            }
            let x = b64url_decode(jwk.get("x").and_then(Value::as_str).unwrap_or_default())
                .ok_or("invalid base64url in JWK x")?;
            let y = b64url_decode(jwk.get("y").and_then(Value::as_str).unwrap_or_default())
                .ok_or("invalid base64url in JWK y")?;
            verify_es512(&x, &y, signing_input, signature)
        }
        "EdDSA" => {
            if kty != "OKP" {
                return Err(format!("alg EdDSA requires an OKP JWK, found kty={kty}"));
            }
            // The JWK crv alone selects the Edwards curve; there is
            // no fallback from one curve to the other.
            let x = b64url_decode(jwk.get("x").and_then(Value::as_str).unwrap_or_default())
                .ok_or("invalid base64url in JWK x")?;
            match jwk.get("crv").and_then(Value::as_str) {
                Some("Ed25519") => verify_eddsa(&x, signing_input, signature),
                Some("Ed448") => verify_ed448(&x, signing_input, signature),
                _ => Err("alg EdDSA requires crv=Ed25519 or crv=Ed448".into()),
            }
        }
        "HS256" | "HS384" | "HS512" => {
            if kty != "oct" {
                return Err(format!(
                    "alg {alg} requires an oct JWK or the client secret, found kty={kty}"
                ));
            }
            let k = b64url_decode(jwk.get("k").and_then(Value::as_str).unwrap_or_default())
                .ok_or("invalid base64url in JWK k")?;
            // An empty/short oct key in a JWKS is forgeable by
            // anyone who can read the (public) JWKS document.
            if k.len() < 16 {
                return Err("oct JWK key is too short for HS* verification".into());
            }
            verify_hmac(alg, &k, signing_input, signature)
        }
        other => Err(format!("unsupported JWT alg: {other}")),
    }
}

fn verify_hmac(
    alg: &str,
    key: &[u8],
    signing_input: &[u8],
    signature: &[u8],
) -> Result<(), String> {
    let expected = hmac(alg, key, signing_input);
    if constant_time_eq(&expected, signature) {
        Ok(())
    } else {
        Err(format!("{alg} signature verification failed"))
    }
}

/// Verify an OIDC ID token against an already-fetched JWKS document
/// (plus the client secret for HS*). Returns the claims payload.
///
/// This is the pure core of oracle `verifyOidcIdToken`
/// (`oidc.js:196-209`); fetching the JWKS stays with the caller.
pub fn verify_oidc_id_token(
    jwks: &Value,
    id_token: &str,
    opts: &OidcVerifyOptions<'_>,
) -> Result<Value, String> {
    if id_token.len() > MAX_ID_TOKEN_BYTES {
        return Err("JWT too large".into());
    }
    let parts: Vec<&str> = id_token.split('.').collect();
    if parts.len() != 3 {
        return Err("Invalid JWT: expected three parts".into());
    }
    let header: Value =
        serde_json::from_slice(&b64url_decode(parts[0]).ok_or("Invalid base64url in JWT header")?)
            .map_err(|_| "Invalid JWT header".to_string())?;
    let alg = header
        .get("alg")
        .and_then(Value::as_str)
        .ok_or("JWT header has no alg")?
        .to_string();
    if alg == "none" {
        return Err("JWT alg \"none\" is not accepted".into());
    }
    if !SUPPORTED_ALGS.contains(&alg.as_str()) {
        return Err(format!("Unsupported JWT alg: {alg}"));
    }
    if !opts.allowed_algs.is_empty() && !opts.allowed_algs.contains(&alg.as_str()) {
        return Err(format!(
            "JWT alg {alg} is not in id_token_signing_alg_values_supported"
        ));
    }
    if let Some(crit) = header.get("crit") {
        // We implement no crit extensions; RFC 7515 §4.3: reject.
        let names: Vec<&str> = crit
            .as_array()
            .map(|a| a.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        if !names.is_empty() {
            return Err(format!(
                "JWT crit extensions not understood: {}",
                names.join(", ")
            ));
        }
        return Err("JWT crit header is malformed".into());
    }
    let kid = header
        .get("kid")
        .and_then(Value::as_str)
        .map(str::to_string);
    let signing_input = format!("{}.{}", parts[0], parts[1]);
    let signature = b64url_decode(parts[2]).ok_or("Invalid base64url in JWT signature")?;
    if signature.is_empty() {
        return Err("JWT signature is empty".into());
    }

    let keys: Vec<&Value> = jwks
        .get("keys")
        .and_then(Value::as_array)
        .map(|a| a.iter().take(MAX_JWKS_KEYS).collect())
        .unwrap_or_default();

    // Candidate keys: kid-exact when the header names one, else every
    // sig-usable key (family/alg checks inside verify_with_jwk reject
    // mismatches, so trying several cannot downgrade the alg).
    let candidates: Vec<&Value> = match &kid {
        Some(k) => keys
            .iter()
            .copied()
            .filter(|j| j.get("kid").and_then(Value::as_str) == Some(k.as_str()))
            .collect(),
        None => keys
            .iter()
            .copied()
            .filter(|j| jwk_usable_for_sig(j))
            .collect(),
    };

    let mut verified = false;
    let mut last_err = String::new();
    for jwk in &candidates {
        if !jwk_usable_for_sig(jwk) {
            last_err = "JWK is not usable for signature verification".into();
            continue;
        }
        match verify_with_jwk(&alg, jwk, signing_input.as_bytes(), &signature) {
            Ok(()) => {
                verified = true;
                break;
            }
            Err(e) => last_err = e,
        }
    }
    // HS* with the client secret (OIDC Core §3.1.3.7). Only when no
    // JWKS key verified — and never as a fallback reinterpretation of
    // an RSA/EC key: the secret is a distinct, configured credential.
    // A kid naming a non-oct JWK blocks this path (alg confusion).
    if !verified && alg.starts_with("HS") {
        let kid_names_asymmetric = kid.is_some()
            && candidates
                .iter()
                .any(|j| j.get("kty").and_then(Value::as_str) != Some("oct"));
        if kid_names_asymmetric {
            return Err(format!(
                "JWT alg {alg} but kid names a non-symmetric JWK (alg confusion rejected)"
            ));
        }
        if let Some(secret) = opts.client_secret.filter(|s| !s.is_empty()) {
            match verify_hmac(
                &alg,
                secret.as_bytes(),
                signing_input.as_bytes(),
                &signature,
            ) {
                Ok(()) => verified = true,
                Err(e) => last_err = e,
            }
        }
    }
    if !verified {
        return Err(if last_err.is_empty() {
            "No matching JWK found".into()
        } else {
            last_err
        });
    }

    let payload: Value =
        serde_json::from_slice(&b64url_decode(parts[1]).ok_or("Invalid base64url in JWT payload")?)
            .map_err(|_| "Invalid JWT payload".to_string())?;

    if let Some(iss) = opts.issuer
        && payload.get("iss").and_then(Value::as_str) != Some(iss)
    {
        return Err("JWT issuer mismatch".into());
    }
    if let Some(aud) = opts.audience {
        let audiences: Vec<&str> = match payload.get("aud") {
            Some(Value::String(s)) => vec![s.as_str()],
            // Every aud entry must be a string; silently dropping
            // non-strings would also undercount audiences for the
            // azp-required-when-multiple rule below.
            Some(Value::Array(a)) if a.iter().all(Value::is_string) => {
                a.iter().filter_map(Value::as_str).collect()
            }
            _ => Vec::new(),
        };
        if !audiences.contains(&aud) {
            return Err("JWT audience mismatch".into());
        }
        // OIDC Core §3.1.3.7: azp required with multiple audiences,
        // and must equal the client id whenever present.
        match payload.get("azp").and_then(Value::as_str) {
            Some(azp) if azp != aud => return Err("JWT authorized party (azp) mismatch".into()),
            None if audiences.len() > 1 => {
                return Err("JWT has multiple audiences but no azp".into());
            }
            _ => {}
        }
    }
    if let Some(nonce) = opts.nonce
        && payload.get("nonce").and_then(Value::as_str) != Some(nonce)
    {
        return Err("JWT nonce mismatch".into());
    }
    let now = opts.now_epoch_secs.unwrap_or_else(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0)
    });
    // OIDC Core §2: an ID token MUST carry `exp`. jose's jwtVerify
    // (oracle) only checks exp when present, so a signed token
    // without one — or with a non-numeric exp that read as absent —
    // verified forever; a leaked token was a permanent credential.
    // Require a NumericDate exp (intentional hardening vs oracle).
    match payload.get("exp").and_then(Value::as_f64) {
        Some(exp) if (now as f64) < exp => {}
        Some(_) => return Err("JWT expired".into()),
        None => return Err("JWT has no valid exp claim".into()),
    }
    if let Some(nbf) = payload.get("nbf") {
        match nbf.as_f64() {
            Some(nbf) if (now as f64) >= nbf => {}
            _ => return Err("JWT not yet valid (nbf)".into()),
        }
    }
    if let Some(iat) = payload.get("iat")
        && iat.as_f64().is_none()
    {
        return Err("JWT iat claim is not a NumericDate".into());
    }
    Ok(payload)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn b64url(data: &[u8]) -> String {
        use base64::Engine as _;
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(data)
    }

    fn token(header: Value, payload: Value, signature: &[u8]) -> String {
        format!(
            "{}.{}.{}",
            b64url(header.to_string().as_bytes()),
            b64url(payload.to_string().as_bytes()),
            b64url(signature)
        )
    }

    #[test]
    fn hmac_rfc4231_case1() {
        // RFC 4231 test case 1 (HMAC-SHA-256).
        let key = [0x0bu8; 20];
        let mac = hmac("HS256", &key, b"Hi There");
        assert_eq!(
            mac.iter().map(|b| format!("{b:02x}")).collect::<String>(),
            "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
        );
    }

    #[test]
    fn es256_openssl_vector() {
        // Independent vector: P-256 key + ECDSA-SHA256 signature
        // produced by OpenSSL (`openssl dgst -sha256 -sign`), private
        // key discarded; only the public JWK + JWS are pinned here.
        let jwks = json!({"keys": [{
            "kty": "EC", "crv": "P-256", "kid": "openssl-es256",
            "x": "pZrxjkRSe-qMdBufG2EQ73kbAp1PzLm3wBEUryXfHSY",
            "y": "H4AgNNGeC0pm0cWlM88GgiEbwlwLBZjOsDpjItEERx0"
        }]});
        let jwt = "eyJhbGciOiJFUzI1NiIsImtpZCI6Im9wZW5zc2wtZXMyNTYiLCJ0eXAiOiJKV1QifQ.eyJpc3MiOiJodHRwczovL2lkcC5leGFtcGxlIiwiYXVkIjoiY2lkIiwic3ViIjoidXNlci0xIiwibm9uY2UiOiJuMSIsImV4cCI6OTk5OTk5OTk5OX0.8Vcua5mPeEdh1D7bBrLf7EfuVf7oQJPJ5jGhEZPCfZkK_gR-Q9l0YwgHzR_Twj15j4e5u-7phjobpJO-SYLvCA";
        let payload = verify_oidc_id_token(
            &jwks,
            jwt,
            &OidcVerifyOptions {
                issuer: Some("https://idp.example"),
                audience: Some("cid"),
                nonce: Some("n1"),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(payload["sub"], "user-1");
        // Tampered payload must fail signature verification.
        let tampered = jwt.replace("dXNlci0x", "dXNlci0y");
        assert!(verify_oidc_id_token(&jwks, &tampered, &Default::default()).is_err());
        // ES256 token against an RSA-only JWKS must fail (family check).
        assert!(verify_oidc_id_token(&json!({"keys": []}), jwt, &Default::default()).is_err());
    }

    #[test]
    fn es384_openssl_vector_and_tamper() {
        // Independent vector: P-384 key + ECDSA-SHA384 signature from
        // OpenSSL (`openssl dgst -sha384 -sign`), private key
        // discarded; only the public JWK + JWS are pinned here.
        let jwks = json!({"keys": [{
            "kty": "EC", "crv": "P-384", "kid": "openssl-es384",
            "x": "tJpkhwJwRld8RkRAJZyOI8mV_FXsZ44XMTS9LtWDQnBLiIpt7Xw-khUpBOOoQXcF",
            "y": "Tw8wPLPMJahZKwA-rNTvtZBRNL5jgXvk_bMcpA-ge9YnfByyH5dy6v0W2lBT2IsM"
        }]});
        let jwt = "eyJhbGciOiJFUzM4NCIsImtpZCI6Im9wZW5zc2wtZXMzODQiLCJ0eXAiOiJKV1QifQ.eyJpc3MiOiJodHRwczovL2lkcC5leGFtcGxlIiwiYXVkIjoiY2lkIiwic3ViIjoidXNlci0xIiwibm9uY2UiOiJuMSIsImV4cCI6OTk5OTk5OTk5OX0.YL8WpPFTiTZR0uXy_ku7wa8a-oG_JMR2zFBvx5UzW-RsFHePl1gxZ1nVQeeP6IFeGf8ACpnFeWZJEKTZuLdM2ObwncHGwurQMvlqVKCuqA6dVK0oZCE9-r-Twx7Q8XBJ";
        let payload = verify_oidc_id_token(
            &jwks,
            jwt,
            &OidcVerifyOptions {
                issuer: Some("https://idp.example"),
                audience: Some("cid"),
                nonce: Some("n1"),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(payload["sub"], "user-1");
        // Tampered payload and tampered signature both fail.
        let tampered = jwt.replace("dXNlci0x", "dXNlci0y");
        assert!(verify_oidc_id_token(&jwks, &tampered, &Default::default()).is_err());
        let mut parts: Vec<&str> = jwt.split('.').collect();
        let mut sig = b64url_decode(parts[2]).unwrap();
        sig[0] ^= 1;
        let bad_sig = b64url(&sig);
        parts[2] = &bad_sig;
        assert!(verify_oidc_id_token(&jwks, &parts.join("."), &Default::default()).is_err());
        // Same key material mislabeled P-256 must not verify ES384.
        let mislabeled = json!({"keys": [{
            "kty": "EC", "crv": "P-256", "kid": "openssl-es384",
            "x": "tJpkhwJwRld8RkRAJZyOI8mV_FXsZ44XMTS9LtWDQnBLiIpt7Xw-khUpBOOoQXcF",
            "y": "Tw8wPLPMJahZKwA-rNTvtZBRNL5jgXvk_bMcpA-ge9YnfByyH5dy6v0W2lBT2IsM"
        }]});
        assert!(verify_oidc_id_token(&mislabeled, jwt, &Default::default()).is_err());
    }

    /// Throwaway ring keypairs for ES384/EdDSA round-trips.
    fn es384_jwk_and_signer() -> (
        Value,
        ring::signature::EcdsaKeyPair,
        ring::rand::SystemRandom,
    ) {
        use ring::signature::KeyPair as _;
        let rng = ring::rand::SystemRandom::new();
        let pkcs8 = ring::signature::EcdsaKeyPair::generate_pkcs8(
            &ring::signature::ECDSA_P384_SHA384_FIXED_SIGNING,
            &rng,
        )
        .unwrap();
        let key_pair = ring::signature::EcdsaKeyPair::from_pkcs8(
            &ring::signature::ECDSA_P384_SHA384_FIXED_SIGNING,
            pkcs8.as_ref(),
            &rng,
        )
        .unwrap();
        let point = key_pair.public_key().as_ref();
        assert_eq!(point.len(), 97);
        assert_eq!(point[0], 0x04);
        let jwk = json!({
            "kty": "EC", "crv": "P-384", "kid": "ec384",
            "x": b64url(&point[1..49]), "y": b64url(&point[49..97])
        });
        (jwk, key_pair, rng)
    }

    fn eddsa_jwk_and_signer() -> (Value, ring::signature::Ed25519KeyPair) {
        use ring::signature::KeyPair as _;
        let rng = ring::rand::SystemRandom::new();
        let pkcs8 = ring::signature::Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
        let key_pair = ring::signature::Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
        let jwk = json!({
            "kty": "OKP", "crv": "Ed25519", "kid": "ed1",
            "x": b64url(key_pair.public_key().as_ref())
        });
        (jwk, key_pair)
    }

    #[test]
    fn es384_and_eddsa_round_trip_and_confusion() {
        let payload =
            json!({"iss": "https://idp.example", "aud": "cid", "sub": "u1", "exp": 9999999999i64});
        let opts = OidcVerifyOptions {
            issuer: Some("https://idp.example"),
            audience: Some("cid"),
            client_secret: Some("the-real-secret"),
            ..Default::default()
        };

        // ES384 valid token verifies; wrong P-384 key does not.
        let (ec_jwk, ec_signer, rng) = es384_jwk_and_signer();
        let header = json!({"alg": "ES384", "kid": "ec384", "typ": "JWT"});
        let input = format!(
            "{}.{}",
            b64url(header.to_string().as_bytes()),
            b64url(payload.to_string().as_bytes())
        );
        let sig = ec_signer.sign(&rng, input.as_bytes()).unwrap();
        assert_eq!(sig.as_ref().len(), 96);
        let es384_tok = format!("{input}.{}", b64url(sig.as_ref()));
        let ec_jwks = json!({"keys": [ec_jwk.clone()]});
        assert_eq!(
            verify_oidc_id_token(&ec_jwks, &es384_tok, &opts).unwrap()["sub"],
            "u1"
        );
        let (other_ec_jwk, _, _) = es384_jwk_and_signer();
        assert!(verify_oidc_id_token(&json!({"keys": [other_ec_jwk]}), &es384_tok, &opts).is_err());

        // EdDSA valid token verifies; tampered signature does not.
        let (ed_jwk, ed_signer) = eddsa_jwk_and_signer();
        let header = json!({"alg": "EdDSA", "kid": "ed1", "typ": "JWT"});
        let input = format!(
            "{}.{}",
            b64url(header.to_string().as_bytes()),
            b64url(payload.to_string().as_bytes())
        );
        let ed_sig = ed_signer.sign(input.as_bytes());
        let ed_tok = format!("{input}.{}", b64url(ed_sig.as_ref()));
        let ed_jwks = json!({"keys": [ed_jwk.clone()]});
        assert_eq!(
            verify_oidc_id_token(&ed_jwks, &ed_tok, &opts).unwrap()["sub"],
            "u1"
        );
        let mut bad = ed_sig.as_ref().to_vec();
        bad[63] ^= 1;
        assert!(
            verify_oidc_id_token(&ed_jwks, &format!("{input}.{}", b64url(&bad)), &opts).is_err()
        );

        // Alg confusion, every direction:
        // (a) ES256 header naming the P-384 key (crv mismatch).
        let header = json!({"alg": "ES256", "kid": "ec384"});
        let tok = token(header, payload.clone(), sig.as_ref());
        assert!(verify_oidc_id_token(&ec_jwks, &tok, &opts).is_err());
        // (b) ES384 header naming the OKP key; EdDSA header naming EC.
        let header = json!({"alg": "ES384", "kid": "ed1"});
        let tok = token(header, payload.clone(), sig.as_ref());
        assert!(verify_oidc_id_token(&ed_jwks, &tok, &opts).is_err());
        let header = json!({"alg": "EdDSA", "kid": "ec384"});
        let tok = token(header, payload.clone(), ed_sig.as_ref());
        assert!(verify_oidc_id_token(&ec_jwks, &tok, &opts).is_err());
        // (c) HS256 signed with the public key bytes, kid naming the
        // EC resp. OKP JWK — never reinterpreted as an HMAC secret,
        // even with a client secret configured.
        for (kid, jwks, key_bytes) in [
            (
                "ec384",
                &ec_jwks,
                b64url_decode(ec_jwk["x"].as_str().unwrap()).unwrap(),
            ),
            (
                "ed1",
                &ed_jwks,
                b64url_decode(ed_jwk["x"].as_str().unwrap()).unwrap(),
            ),
        ] {
            let header = json!({"alg": "HS256", "kid": kid});
            let input = format!(
                "{}.{}",
                b64url(header.to_string().as_bytes()),
                b64url(payload.to_string().as_bytes())
            );
            let mac = hmac("HS256", &key_bytes, input.as_bytes());
            let tok = format!("{input}.{}", b64url(&mac));
            let err = verify_oidc_id_token(jwks, &tok, &opts).unwrap_err();
            assert!(err.contains("confusion") || err.contains("oct"), "{err}");
        }
        // (d) OKP key with a non-Edwards curve, ES512 header naming
        // the P-384 key (crv mismatch), and alg=none.
        let mut x25519_jwk = ed_jwk.clone();
        x25519_jwk["crv"] = json!("X25519");
        assert!(verify_oidc_id_token(&json!({"keys": [x25519_jwk]}), &ed_tok, &opts).is_err());
        let header = json!({"alg": "ES512", "kid": "ec384"});
        let tok = token(header, payload.clone(), sig.as_ref());
        assert!(verify_oidc_id_token(&ec_jwks, &tok, &opts).is_err());
        let header = json!({"alg": "none", "kid": "ed1"});
        let tok = token(header, payload, b"x");
        assert!(verify_oidc_id_token(&ed_jwks, &tok, &opts).is_err());
    }

    // OpenSSL-generated ES512/Ed448 vectors (throwaway keys, private
    // halves discarded after `openssl dgst -sha512 -sign` resp.
    // `openssl pkeyutl -sign -rawin`; both self-verified with
    // OpenSSL before pinning). Payload is the same claims shape as
    // the ES256/ES384 vectors above.
    const ES512_JWK_X: &str =
        "AXZK6lKzKT9AMZVSCpaNOAw3zkhjN-wH-rEJ4CLNJGCVxFm9NW6z4pTpKI5O6YS91BPHGKQT1G6GgT1-p97J7qbg";
    const ES512_JWK_Y: &str =
        "AfdEB9jRbfLauqFVKpy7dQr37if843jdfPefplYspd6PpSDfNXrwgLCMyYWyMnQF_gnf5RhLCz4GvmzQoxsS7oWd";
    const ES512_JWT: &str = "eyJhbGciOiJFUzUxMiIsImtpZCI6Im9wZW5zc2wtZXM1MTIiLCJ0eXAiOiJKV1QifQ.eyJpc3MiOiJodHRwczovL2lkcC5leGFtcGxlIiwiYXVkIjoiY2lkIiwic3ViIjoidXNlci0xIiwibm9uY2UiOiJuMSIsImV4cCI6OTk5OTk5OTk5OX0.AFmsl-yxrfIX67wS_pO_XAOZFSyz9OIMiZayw2XF0dc-MrN5w919Dd7OLlLk2aJwA7VWysKdkuw7UFiWtOWfLRKlASoRZbboN-dc-ARgM1DS2c0ImdpTW630-eTKUZyv9wlqKsahNuK2pdrB43ZLXuwLzLS4IYDeep0JI44KihO-Nr2c";
    const ED448_JWK_X: &str =
        "YmGuIL-Hyf697qyvL_7-D3bHn9H7OMgO2AJIQNgOEcLNLbakzlnECP8HEhI1f4fWNOxY1LYJSk0A";
    const ED448_JWT: &str = "eyJhbGciOiJFZERTQSIsImtpZCI6Im9wZW5zc2wtZWQ0NDgiLCJ0eXAiOiJKV1QifQ.eyJpc3MiOiJodHRwczovL2lkcC5leGFtcGxlIiwiYXVkIjoiY2lkIiwic3ViIjoidXNlci0xIiwibm9uY2UiOiJuMSIsImV4cCI6OTk5OTk5OTk5OX0.uu_gKJg2GFuT2Nwi-lLTpntDd9RiwWVpwr9Pm5PgXf4b8cixB5RKR9cSN4Picyhh61BkmSAnAPOAyYlakDob-jTqezwtA9ir1KMYYV5_DRsfIb1yjyz9Jz_dXNAMJ5AzNQbFL2DDPyMu11g8K4LtWiMA";

    fn es512_jwks() -> Value {
        json!({"keys": [{
            "kty": "EC", "crv": "P-521", "kid": "openssl-es512",
            "x": ES512_JWK_X, "y": ES512_JWK_Y
        }]})
    }

    fn ed448_jwks() -> Value {
        json!({"keys": [{
            "kty": "OKP", "crv": "Ed448", "kid": "openssl-ed448", "x": ED448_JWK_X
        }]})
    }

    #[test]
    fn es512_openssl_vector_and_confusion() {
        let opts = OidcVerifyOptions {
            issuer: Some("https://idp.example"),
            audience: Some("cid"),
            nonce: Some("n1"),
            client_secret: Some("the-real-secret"),
            ..Default::default()
        };
        let payload = verify_oidc_id_token(&es512_jwks(), ES512_JWT, &opts).unwrap();
        assert_eq!(payload["sub"], "user-1");

        let parts: Vec<&str> = ES512_JWT.split('.').collect();
        let sig = b64url_decode(parts[2]).unwrap();
        assert_eq!(sig.len(), 132);
        let x = b64url_decode(ES512_JWK_X).unwrap();
        let y = b64url_decode(ES512_JWK_Y).unwrap();
        assert_eq!((x.len(), y.len()), (66, 66));
        let input = format!("{}.{}", parts[0], parts[1]);

        // Tampered payload / signature.
        let tampered = ES512_JWT.replace("dXNlci0x", "dXNlci0y");
        assert!(verify_oidc_id_token(&es512_jwks(), &tampered, &opts).is_err());
        let mut bad = sig.clone();
        bad[131] ^= 1;
        assert!(verify_es512(&x, &y, input.as_bytes(), &bad).is_err());
        // Wrong-length signature and coordinates.
        assert!(verify_es512(&x, &y, input.as_bytes(), &sig[..131]).is_err());
        let mut long_sig = sig.clone();
        long_sig.push(0);
        assert!(verify_es512(&x, &y, input.as_bytes(), &long_sig).is_err());
        let mut long_x = vec![0u8];
        long_x.extend_from_slice(&x);
        assert!(verify_es512(&long_x, &y, input.as_bytes(), &sig).is_err());
        assert!(verify_es512(&[], &y, input.as_bytes(), &sig).is_err());
        // Point not on P-521.
        let mut off_curve_y = y.clone();
        off_curve_y[65] ^= 1;
        let err = verify_es512(&x, &off_curve_y, input.as_bytes(), &sig).unwrap_err();
        assert!(err.contains("not on P-521"), "{err}");
        // r/s zero or >= n.
        for bad_sig in [
            [vec![0u8; 66], sig[66..].to_vec()].concat(),
            [sig[..66].to_vec(), vec![0u8; 66]].concat(),
            [vec![0xffu8; 66], sig[66..].to_vec()].concat(),
            [sig[..66].to_vec(), vec![0xffu8; 66]].concat(),
        ] {
            assert!(verify_es512(&x, &y, input.as_bytes(), &bad_sig).is_err());
        }

        // Same key material under the wrong crv / kty never verifies.
        for (kty, crv) in [
            ("EC", "P-256"),
            ("EC", "P-384"),
            ("OKP", "Ed448"),
            ("OKP", "Ed25519"),
            ("RSA", "P-521"),
            ("oct", "P-521"),
        ] {
            let jwks = json!({"keys": [{
                "kty": kty, "crv": crv, "kid": "openssl-es512",
                "x": ES512_JWK_X, "y": ES512_JWK_Y, "k": ES512_JWK_X
            }]});
            assert!(
                verify_oidc_id_token(&jwks, ES512_JWT, &opts).is_err(),
                "kty={kty} crv={crv} must not verify ES512"
            );
        }
        // ES512 token naming the Ed448 OKP key, and other algs naming
        // the P-521 key.
        let mut ed448_as_es512 = ed448_jwks();
        ed448_as_es512["keys"][0]["kid"] = json!("openssl-es512");
        assert!(verify_oidc_id_token(&ed448_as_es512, ES512_JWT, &opts).is_err());
        let claims = json!({"iss": "https://idp.example", "aud": "cid", "exp": 9999999999i64});
        for alg in ["ES256", "ES384", "EdDSA", "none"] {
            let tok = token(
                json!({"alg": alg, "kid": "openssl-es512"}),
                claims.clone(),
                &sig,
            );
            assert!(
                verify_oidc_id_token(&es512_jwks(), &tok, &opts).is_err(),
                "alg={alg} naming the P-521 key must fail"
            );
        }
        // HS256 signed with the P-521 x bytes, kid naming the EC JWK.
        let header = json!({"alg": "HS256", "kid": "openssl-es512"});
        let hs_input = format!(
            "{}.{}",
            b64url(header.to_string().as_bytes()),
            b64url(claims.to_string().as_bytes())
        );
        let mac = hmac("HS256", &x, hs_input.as_bytes());
        let err = verify_oidc_id_token(
            &es512_jwks(),
            &format!("{hs_input}.{}", b64url(&mac)),
            &opts,
        )
        .unwrap_err();
        assert!(err.contains("confusion") || err.contains("oct"), "{err}");
    }

    #[test]
    fn ed448_rfc8032_openssl_and_confusion() {
        let hex = |s: &str| -> Vec<u8> {
            (0..s.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
                .collect()
        };
        // RFC 8032 §7.2: empty message and 1-byte (0x03) message,
        // both pure Ed448 with empty context.
        let pk = hex(
            "5fd7449b59b461fd2ce787ec616ad46a1da1342485a70e1f8a0ea75d80e96778\
             edf124769b46c7061bd6783df1e50f6cd1fa1abeafe8256180",
        );
        let sig = hex(
            "533a37f6bbe457251f023c0d88f976ae2dfb504a843e34d2074fd823d41a591f2\
             b233f034f628281f2fd7a22ddd47d7828c59bd0a21bfd3980ff0d2028d4b18a9\
             df63e006c5d1c2d345b925d8dc00b4104852db99ac5c7cdda8530a113a0f4dbb\
             61149f05a7363268c71d95808ff2e652600",
        );
        assert_eq!((pk.len(), sig.len()), (57, 114));
        verify_ed448(&pk, b"", &sig).unwrap();
        assert!(verify_ed448(&pk, b"x", &sig).is_err());
        let pk2 = hex(
            "43ba28f430cdff456ae531545f7ecd0ac834a55d9358c0372bfa0c6c6798c086\
             6aea01eb00742802b8438ea4cb82169c235160627b4c3a9480",
        );
        let sig2 = hex(
            "26b8f91727bd62897af15e41eb43c377efb9c610d48f2335cb0bd0087810f435\
             2541b143c4b981b7e18f62de8ccdf633fc1bf037ab7cd779805e0dbcc0aae1cb\
             cee1afb2e027df36bc04dcecbf154336c19f0af7e0a6472905e799f1953d2a0f\
             f3348ab21aa4adafd1d234441cf807c03a00",
        );
        verify_ed448(&pk2, &[0x03], &sig2).unwrap();
        assert!(verify_ed448(&pk2, b"", &sig2).is_err());

        // OpenSSL Ed448 JWS vector.
        let opts = OidcVerifyOptions {
            issuer: Some("https://idp.example"),
            audience: Some("cid"),
            nonce: Some("n1"),
            client_secret: Some("the-real-secret"),
            ..Default::default()
        };
        let payload = verify_oidc_id_token(&ed448_jwks(), ED448_JWT, &opts).unwrap();
        assert_eq!(payload["sub"], "user-1");
        let tampered = ED448_JWT.replace("dXNlci0x", "dXNlci0y");
        assert!(verify_oidc_id_token(&ed448_jwks(), &tampered, &opts).is_err());

        let parts: Vec<&str> = ED448_JWT.split('.').collect();
        let sig = b64url_decode(parts[2]).unwrap();
        let x = b64url_decode(ED448_JWK_X).unwrap();
        assert_eq!((x.len(), sig.len()), (57, 114));
        let input = format!("{}.{}", parts[0], parts[1]);
        let mut bad = sig.clone();
        bad[0] ^= 1;
        assert!(verify_ed448(&x, input.as_bytes(), &bad).is_err());
        // Wrong-length key / signature.
        assert!(verify_ed448(&x[..56], input.as_bytes(), &sig).is_err());
        let mut long_x = x.clone();
        long_x.push(0);
        assert!(verify_ed448(&long_x, input.as_bytes(), &sig).is_err());
        assert!(verify_ed448(&x, input.as_bytes(), &sig[..113]).is_err());
        let mut long_sig = sig.clone();
        long_sig.push(0);
        assert!(verify_ed448(&x, input.as_bytes(), &long_sig).is_err());
        // Non-canonical / zero S.
        for mutate in [
            |s: &mut Vec<u8>| s[113] = 1,
            |s: &mut Vec<u8>| s[57..].fill(0xff),
            |s: &mut Vec<u8>| s[57..].fill(0),
        ] {
            let mut bad = sig.clone();
            mutate(&mut bad);
            assert!(verify_ed448(&x, input.as_bytes(), &bad).is_err());
        }
        // Identity and small-order public keys; non-canonical
        // encodings (spare bits in byte 57, y == p).
        let mut identity = vec![0u8; 57];
        identity[0] = 1;
        assert!(verify_ed448(&identity, input.as_bytes(), &sig).is_err());
        assert!(verify_ed448(&[0u8; 57], input.as_bytes(), &sig).is_err());
        let mut junk_bits = x.clone();
        junk_bits[56] |= 0x01;
        assert!(verify_ed448(&junk_bits, input.as_bytes(), &sig).is_err());
        let mut y_eq_p = vec![0xffu8; 56];
        y_eq_p[28] = 0xfe;
        y_eq_p.push(0);
        assert!(verify_ed448(&y_eq_p, input.as_bytes(), &sig).is_err());
        // Identity R component.
        let mut bad_r = sig.clone();
        bad_r[..57].copy_from_slice(&identity);
        assert!(verify_ed448(&x, input.as_bytes(), &bad_r).is_err());

        // Same key material under the wrong crv / kty never verifies.
        for (kty, crv) in [
            ("OKP", "Ed25519"),
            ("OKP", "X448"),
            ("OKP", "X25519"),
            ("EC", "P-521"),
            ("RSA", "Ed448"),
            ("oct", "Ed448"),
        ] {
            let jwks = json!({"keys": [{
                "kty": kty, "crv": crv, "kid": "openssl-ed448",
                "x": ED448_JWK_X, "y": ED448_JWK_X, "k": ED448_JWK_X
            }]});
            assert!(
                verify_oidc_id_token(&jwks, ED448_JWT, &opts).is_err(),
                "kty={kty} crv={crv} must not verify Ed448"
            );
        }
        // Ed448 token naming an Ed25519 key and vice versa (kid
        // relabeled so selection reaches the crv dispatch).
        let (mut ed25519_jwk, ed25519_signer) = eddsa_jwk_and_signer();
        ed25519_jwk["kid"] = json!("openssl-ed448");
        assert!(verify_oidc_id_token(&json!({"keys": [ed25519_jwk]}), ED448_JWT, &opts).is_err());
        let claims = json!({"iss": "https://idp.example", "aud": "cid", "exp": 9999999999i64});
        let header = json!({"alg": "EdDSA", "kid": "ed1", "typ": "JWT"});
        let ed_input = format!(
            "{}.{}",
            b64url(header.to_string().as_bytes()),
            b64url(claims.to_string().as_bytes())
        );
        let ed25519_sig = ed25519_signer.sign(ed_input.as_bytes());
        let ed25519_tok = format!("{ed_input}.{}", b64url(ed25519_sig.as_ref()));
        let mut ed448_as_ed1 = ed448_jwks();
        ed448_as_ed1["keys"][0]["kid"] = json!("ed1");
        assert!(verify_oidc_id_token(&ed448_as_ed1, &ed25519_tok, &opts).is_err());
        // ES512 / none headers naming the Ed448 key.
        for alg in ["ES512", "ES384", "none"] {
            let tok = token(
                json!({"alg": alg, "kid": "openssl-ed448"}),
                claims.clone(),
                &sig,
            );
            assert!(
                verify_oidc_id_token(&ed448_jwks(), &tok, &opts).is_err(),
                "alg={alg} naming the Ed448 key must fail"
            );
        }
        // HS256 signed with the Ed448 public-key bytes, kid naming
        // the OKP JWK.
        let header = json!({"alg": "HS256", "kid": "openssl-ed448"});
        let hs_input = format!(
            "{}.{}",
            b64url(header.to_string().as_bytes()),
            b64url(claims.to_string().as_bytes())
        );
        let mac = hmac("HS256", &x, hs_input.as_bytes());
        let err = verify_oidc_id_token(
            &ed448_jwks(),
            &format!("{hs_input}.{}", b64url(&mac)),
            &opts,
        )
        .unwrap_err();
        assert!(err.contains("confusion") || err.contains("oct"), "{err}");
    }

    #[test]
    fn eddsa_rfc8032_vector() {
        // RFC 8032 §7.1 TEST 1 (empty message).
        let hex = |s: &str| -> Vec<u8> {
            (0..s.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
                .collect()
        };
        let pk = hex("d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a");
        let sig = hex(
            "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e06522490155\
             5fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b",
        );
        verify_eddsa(&pk, b"", &sig).unwrap();
        assert!(verify_eddsa(&pk, b"x", &sig).is_err());
    }

    #[test]
    fn none_and_confusion_rejected() {
        let payload = json!({"iss": "https://idp.example", "aud": "cid", "exp": 9999999999i64});
        // alg=none with empty signature segment content.
        let none_tok = token(json!({"alg": "none"}), payload.clone(), b"x");
        let err =
            verify_oidc_id_token(&json!({"keys": []}), &none_tok, &Default::default()).unwrap_err();
        assert!(err.contains("none"), "{err}");

        // HS256 token signed with the RSA public key bytes as HMAC key,
        // kid naming the RSA JWK — classic confusion; must reject even
        // though the HMAC itself is "correct" for that key material.
        let rsa_key = crate::rsa_keys::generate_rsa2048().unwrap();
        use rsa::traits::PublicKeyParts as _;
        let pubkey = rsa::PublicKey::from(&rsa_key);
        let n_b64 = b64url(&pubkey.n().to_be_bytes_trimmed_vartime());
        let jwks = json!({"keys": [{
            "kty": "RSA", "kid": "rsa1", "n": n_b64, "e": b64url(&pubkey.e().to_be_bytes_trimmed_vartime())
        }]});
        let header = json!({"alg": "HS256", "kid": "rsa1"});
        let input = format!(
            "{}.{}",
            b64url(header.to_string().as_bytes()),
            b64url(payload.to_string().as_bytes())
        );
        let sig = hmac(
            "HS256",
            &pubkey.n().to_be_bytes_trimmed_vartime(),
            input.as_bytes(),
        );
        let confused = format!("{input}.{}", b64url(&sig));
        let err = verify_oidc_id_token(
            &jwks,
            &confused,
            &OidcVerifyOptions {
                client_secret: Some("the-real-secret"),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(err.contains("confusion") || err.contains("oct"), "{err}");
    }

    #[test]
    fn hs256_client_secret_round_trip_and_wrong_secret() {
        let payload = json!({"iss": "https://idp.example", "aud": "cid", "nonce": "n1", "exp": 9999999999i64});
        let header = json!({"alg": "HS256", "typ": "JWT"});
        let input = format!(
            "{}.{}",
            b64url(header.to_string().as_bytes()),
            b64url(payload.to_string().as_bytes())
        );
        let sig = hmac("HS256", b"client-secret-value", input.as_bytes());
        let tok = format!("{input}.{}", b64url(&sig));
        let ok = verify_oidc_id_token(
            &json!({"keys": []}),
            &tok,
            &OidcVerifyOptions {
                issuer: Some("https://idp.example"),
                audience: Some("cid"),
                nonce: Some("n1"),
                client_secret: Some("client-secret-value"),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(ok["aud"], "cid");
        assert!(
            verify_oidc_id_token(
                &json!({"keys": []}),
                &tok,
                &OidcVerifyOptions {
                    client_secret: Some("wrong"),
                    ..Default::default()
                },
            )
            .is_err()
        );
        // No secret configured → HS256 cannot verify.
        assert!(verify_oidc_id_token(&json!({"keys": []}), &tok, &Default::default()).is_err());
    }
}

/// Test IdP ES256 keypair + signer (deterministic `k` from
/// SHA-256(d || signing_input); test fixtures only, never production).
#[cfg(any(test, feature = "test-fixtures"))]
#[allow(clippy::items_after_test_module)]
pub fn es256_test_keypair() -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    // Fixed private scalar d (test-only), Q = d*G.
    let d = BigUint::parse_bytes(
        b"c9a3e7f15b2d4806a1f39c52e8b74d06f2a91c3e5d708b46a9f1c2e3d4b5a697",
        16,
    )
    .expect("constant");
    let (p, _b, _n, gx, gy) = p256_params();
    let (qx, qy) = ec_mul(&d, &Some((gx, gy)), &p).expect("d*G");
    let pad32 = |v: &BigUint| {
        let bytes = v.to_bytes_be();
        let mut out = vec![0u8; 32usize.saturating_sub(bytes.len())];
        out.extend_from_slice(&bytes);
        out
    };
    (pad32(&qx), pad32(&qy), pad32(&d))
}

#[cfg(any(test, feature = "test-fixtures"))]
#[allow(clippy::items_after_test_module)]
pub fn sign_es256_for_test(d_bytes: &[u8], signing_input: &[u8]) -> Vec<u8> {
    let (p, _b, n, gx, gy) = p256_params();
    let d = BigUint::from_bytes_be(d_bytes);
    let e = BigUint::from_bytes_be(&sha2::Sha256::digest(signing_input));
    let mut k_seed = d_bytes.to_vec();
    k_seed.extend_from_slice(signing_input);
    let k = BigUint::from_bytes_be(&sha2::Sha256::digest(&k_seed)) % (&n - BigUint::from(1u32))
        + BigUint::from(1u32);
    let (rx, _) = ec_mul(&k, &Some((gx, gy)), &p).expect("k*G");
    let r = rx % &n;
    let k_inv = mod_inv(&k, &n).expect("k invertible");
    let s = &k_inv * ((&e + &r * &d) % &n) % &n;
    let pad32 = |v: &BigUint| {
        let bytes = v.to_bytes_be();
        let mut out = vec![0u8; 32usize.saturating_sub(bytes.len())];
        out.extend_from_slice(&bytes);
        out
    };
    let mut sig = pad32(&r);
    sig.extend_from_slice(&pad32(&s));
    sig
}
